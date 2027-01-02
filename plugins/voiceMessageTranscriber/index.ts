import { addMessageAccessory, refreshMessageAccessories, removeMessageAccessory } from "@api/MessageAccessories";
import { MessageStore } from "@api/Stores";
import { definePluginSettings } from "@api/Settings";
import * as Storage from "@api/Storage";
import { copyToClipboard } from "@utils/clipboard";
import { Devs, EquicordDevs } from "@utils/constants";
import { confirmAction, openModal } from "@utils/modal";
import { cancelVoiceTranscription, hasVoicePlayerButton, showToast, transcribeVoiceMessage, voiceModelCache } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";
import { getContextMessage } from "../viewRaw/messageContext";
import { languages } from "./languages";

type Options = { language: string; translate: boolean; };

const CACHE_KEY = "whisperCache";
const IS_VOICE_MESSAGE = 1 << 13;

const LEGACY_MODELS: Record<string, string> = {
    "Xenova/whisper-tiny": "onnx-community/whisper-tiny",
    "Xenova/whisper-base": "onnx-community/whisper-base",
    "Xenova/whisper-small": "onnx-community/whisper-small",
    "Xenova/whisper-medium": "onnx-community/whisper-large-v3-turbo",
};

let running = false;
let nextRunId = 0;
const opened = new Set<string>();
const timed = new Set<string>();
const timestamp = /^\[00:(\d\d:\d\d)\.\d{3} --> 00:(\d\d:\d\d)\.\d{3}\]\s*/;
let pending: {
    id: string;
    messageId: string;
    key: string;
    status: string;
    partial?: string;
    retry: () => void;
    options?: Options;
    progress?: Equicord.CustomModalHandle;
} | undefined;
let failure: { key: string; error: string; } | undefined;

function cancelPending() {
    if (!pending) return;
    const { id, messageId, progress } = pending;
    pending = undefined;
    cancelVoiceTranscription?.(id);
    progress?.close();
    if (opened.delete(messageId)) refreshMessageAccessories(messageId);
}

function getCache(): Record<string, string> {
    const raw = Storage.get<unknown>(CACHE_KEY, {});
    return raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Record<string, string>) : {};
}

function getCacheByteSize(cache: Record<string, string>): number {
    let bytes = 0;
    for (const [k, v] of Object.entries(cache)) {
        if (typeof v === "string") bytes += new TextEncoder().encode(k + v).length;
    }
    return bytes;
}

function formatSize(bytes: number): string {
    if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(2)} MB`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${bytes} B`;
}

function findVoiceAttachment(msg?: Record<string, any>): Record<string, any> | undefined {
    if (!msg || !Array.isArray(msg.attachments)) return undefined;
    const isVoice = (Number(msg.flags ?? 0) & IS_VOICE_MESSAGE) !== 0;
    return msg.attachments.find((att: Record<string, any>) => {
        const ogg = /^audio\/ogg\b/i.test(att?.content_type ?? "") || /\.ogg$/i.test(att?.filename ?? "");
        return ogg || Boolean(att?.waveform) || (isVoice && String(att?.content_type ?? "").startsWith("audio/"));
    });
}

function cacheKey(messageId: string, { language, translate }: Options = settings.store) {
    const { selectedModel, useGpu, quantized } = settings.store;
    return [messageId, selectedModel, !useGpu && quantized ? "q5" : "full", language.trim().toLowerCase() || "auto", translate ? "translate" : "transcribe"].join(":");
}

function transcript(messageId: string, url: string, options: Options = settings.store) {
    const cache = getCache();
    const legacy = !options.translate && options.language === "auto";
    const text = cache[cacheKey(messageId, options)] || (legacy && (cache[messageId] || cache[url]));
    return typeof text === "string" && text.trim() ? text : undefined;
}

function formatTranscript(text: string, showTimes: boolean) {
    if (!timestamp.test(text)) return text;
    return text.split(/\r?\n/).map(line => line.replace(timestamp, showTimes ? "[$1 - $2] " : "")).join(showTimes ? "\n" : " ");
}

function displayTranscript(messageId: string, text: string, options?: Options) {
    if (!options) {
        refreshMessageAccessories(messageId);
        return;
    }
    let showTimes = false;
    function result() {
        const footer: Equicord.CustomModalFooterButton[] = [];
        if (timestamp.test(text)) footer.push({
            id: "timestamps", label: showTimes ? "Hide Timestamps" : "Show Timestamps", action: "timestamps", variant: "secondary",
        });
        footer.push({ id: "copy", label: "Copy Text", action: "copy" });
        const body: Equicord.UiNode = {
            type: "scroll", maxHeight: 420, children: [{ type: "text", text: formatTranscript(text, showTimes) }],
        };
        return { body, footer };
    }
    const modal = openModal({
        title: options.translate ? "Voice Message Translation" : "Voice Message Transcription",
        size: "md", ...result(),
        onAction(action) {
            if (action === "timestamps") {
                showTimes = !showTimes;
                modal.update(result());
            } else if (action === "copy" && copyToClipboard?.(formatTranscript(text, showTimes))) {
                showToast?.("Copied transcription to clipboard.", "success");
            }
        },
    });
}

const settings = definePluginSettings({
    embed: {
        onChange: () => refreshMessageAccessories(),
        type: OptionType.BOOLEAN,
        description: "Display transcription directly in the voice message attachment instead of a modal.",
        default: false,
        restartNeeded: false,
    },
    maintainHorizontal: {
        onChange: () => refreshMessageAccessories(),
        type: OptionType.BOOLEAN,
        description: "Maintain horizontal size for the embedded transcription box and expand vertically.",
        default: false,
        restartNeeded: false,
    },
    language: {
        type: OptionType.STRING,
        description: "Spoken language code, or auto to detect it.",
        default: "auto",
        onChange: () => refreshMessageAccessories(),
    },
    translate: {
        type: OptionType.BOOLEAN,
        description: "Translate speech into English.",
        default: false,
        onChange: () => refreshMessageAccessories(),
    },
    selectedModel: {
        onChange: () => refreshMessageAccessories(),
        type: OptionType.SELECT,
        description: "Whisper.cpp model. Missing models download after confirmation.",
        options: [
            { label: "Tiny (Fastest, lowest accuracy)", value: "onnx-community/whisper-tiny" },
            { label: "Base (Recommended)", value: "onnx-community/whisper-base", default: true },
            { label: "Small", value: "onnx-community/whisper-small" },
            { label: "Large v3 Turbo (Best accuracy, GPU recommended)", value: "onnx-community/whisper-large-v3-turbo" },
        ],
        restartNeeded: false,
    },
    useGpu: {
        onChange: () => refreshMessageAccessories(),
        type: OptionType.BOOLEAN,
        description: "Allow GPU acceleration with a compatible whisper-cli build.",
        default: true,
        restartNeeded: false,
    },
    quantized: {
        onChange: () => refreshMessageAccessories(),
        type: OptionType.BOOLEAN,
        description: "Use quantized models when running on CPU (smaller size, slight quality loss).",
        default: true,
        restartNeeded: false,
    },
    deleteModalFiles: {
        type: OptionType.COMPONENT,
        description: "Delete cached files from storage.",
        render(): Equicord.UiNode {
            let bytes: number;
            try {
                bytes = voiceModelCache?.("size") ?? 0;
            } catch {
                return { type: "text", text: "Could not read the model cache." };
            }
            return {
                type: "button", id: "vmt-clear-models", action: "clear", variant: "danger",
                label: `Delete all cached files (${(bytes / 1024 / 1024).toFixed(2)} MB)`, disabled: bytes === 0,
            };
        },
        onAction(action: string) {
            if (action !== "clear") return;
            try {
                voiceModelCache?.("clear");
            } catch (error) {
                showToast?.(error instanceof Error ? error.message : "Could not delete cached files.", "critical");
            }
        },
    },
    clearTranscripts: {
        type: OptionType.COMPONENT,
        description: "Clear saved transcripts.",
        render(): Equicord.UiNode {
            const cache = getCache();
            const count = Object.keys(cache).length;
            const sizeLabel = formatSize(getCacheByteSize(cache));
            return {
                type: "row",
                gap: 8,
                justify: "between",
                children: [
                    {
                        type: "text",
                        text: count > 0
                            ? `${count} cached transcription(s) stored locally (${sizeLabel})`
                            : "No cached transcriptions stored locally",
                        color: "muted",
                    },
                    {
                        type: "button",
                        id: "vmt-clear-cache",
                        label: `Clear transcripts (${sizeLabel})`,
                        icon: "icons/Trash.svg",
                        variant: "danger",
                        disabled: count === 0,
                        action: "clear",
                    },
                ],
            };
        },
        onAction(action: string) {
            if (action === "clear") {
                cancelPending();
                failure = undefined;
                opened.clear();
                timed.clear();
                Storage.set(CACHE_KEY, {});
                refreshMessageAccessories();
                showToast?.("Cleared transcripts.", "success");
            }
        },
    },
});

async function handleTranscribeClick(event: { channelId?: string; messageId?: string; }): Promise<void> {
    const msg = await getContextMessage(event);
    if (!running) return;
    const att = findVoiceAttachment(msg);
    if (!msg || !att) {
        showToast?.("VoiceMessageTranscriber: no voice message attachment on this message.", "info");
        return;
    }
    const messageId = String(msg.id);
    if (settings.store.embed && opened.delete(messageId)) {
        timed.delete(messageId);
        if (pending?.messageId === messageId) cancelPending();
        refreshMessageAccessories(messageId);
        return;
    }
    const url = att.url;
    if (settings.store.embed && (transcript(messageId, url) || pending?.messageId === messageId)) {
        opened.add(messageId);
        refreshMessageAccessories(messageId);
        return;
    }
    const options = settings.store.embed ? undefined : {
        language: settings.store.language.trim().toLowerCase() || "auto", translate: settings.store.translate,
    };
    function start(download?: string) {
        if (!running) return;
        const cached = transcript(messageId, url, options);
        if (cached) return displayTranscript(messageId, cached, options);
        if (!transcribeVoiceMessage || !url) {
            showToast?.("Voice transcription is unavailable.", "critical");
            return;
        }
        try {
            const id = `${messageId}:${Date.now()}:${++nextRunId}`;
            const { selectedModel, useGpu, quantized } = settings.store;
            const { language, translate } = options ?? settings.store;
            const result = transcribeVoiceMessage({
                id, url, model: selectedModel, gpu: useGpu, quantized, download,
                language: language.trim().toLowerCase() || "auto", translate,
            });
            if (!result) {
                showToast?.("A transcription is already running.", "info");
                return;
            }
            if (typeof result === "object") {
                confirmAction({
                    title: "Download Whisper Model",
                    body: `Download ${result.file} (${formatSize(result.bytes)}) from Hugging Face? Audio stays on this device.`,
                    confirmText: "Download",
                    onConfirm: () => start(result.file),
                });
                return;
            }
            pending = {
                id, messageId, key: cacheKey(messageId, options), options, retry: start,
                status: download ? "Loading Model..." : "Downloading Audio...",
            };
            failure = undefined;
            if (!options) {
                opened.add(messageId);
                refreshMessageAccessories(messageId);
                return;
            }
            pending.progress = openModal({
                title: options.translate ? "Voice Message Translation" : "Voice Message Transcription",
                size: "md",
                body: { type: "text", text: pending.status },
                footer: [{ id: "cancel", label: "Cancel", action: "cancel", variant: "secondary" }],
                onAction(action) {
                    if (action === "cancel" && pending?.id === id) cancelPending();
                },
                onClose() {
                    if (pending?.id === id) cancelPending();
                },
            });
        } catch {
            showToast?.("Could not start voice transcription.", "critical");
        }
    }
    if (!options) return start();
    let search = "";
    function body({ language, translate }: Options): Equicord.UiNode {
        const query = search.trim().toLowerCase();
        const choices = Object.entries(languages).filter(([code, name]) => code === query || name.toLowerCase().includes(query));
        return {
            type: "stack", gap: 10, children: [
                { type: "text", text: "Audio Language", weight: 600 },
                { type: "input", id: "search", action: "search", value: search, placeholder: languages[language] ?? language },
                choices.length ? {
                    type: "scroll", maxHeight: 200, gap: 4, children: choices.map(([code, label]) => ({
                        type: "button", id: code, label, action: "language:" + code, size: "small",
                        variant: code === language ? "primary" : "secondary",
                    })),
                } : { type: "text", text: "No matching languages", color: "muted" },
                { type: "text", text: "Action", weight: 600 },
                { type: "select", id: "task", action: "task", value: translate ? "translate" : "transcribe", options: [
                    { label: "Transcribe", value: "transcribe" },
                    { label: "Translate to English", value: "translate" },
                ] },
            ],
        };
    }
    const modal = openModal({
        title: "Transcription Options", size: "md", body: body(options),
        footer: [{ id: "start", label: "Start", action: "start" }],
        onAction(action, value) {
            if (action === "start") {
                modal.close();
                start();
                return;
            }
            if (action === "search") search = value ?? "";
            if (action.startsWith("language:") && Object.hasOwn(languages, action.slice(9))) {
                options.language = action.slice(9);
                search = "";
            }
            if (action === "task") options.translate = value === "translate";
            modal.update({ body: body(options) });
        },
    });
}

definePlugin({
    name: "VoiceMessageTranscriber",
    description: "Transcribes voice messages locally using FFmpeg and whisper-cli.",
    tags: ["Chat", "Media", "Utility", "Voice"],
    authors: [Devs.TheSun, EquicordDevs.tt],
    settings,

    start() {
        running = true;
        const migrated = LEGACY_MODELS[String(settings.store.selectedModel)];
        if (migrated) {
            settings.store.selectedModel = migrated as typeof settings.store.selectedModel;
        }

        addMessageAccessory("VoiceMessageTranscriber", ({ message }) => {
            if (!settings.store.embed || !opened.has(message.id)) return null;
            const att = findVoiceAttachment(message);
            if (!att) return null;
            const text = transcript(message.id, att.url);
            const key = cacheKey(message.id);
            const job = pending?.key === key ? pending : undefined;
            const error = failure?.key === key ? failure.error : undefined;
            if (!text && !job && !error) return null;
            return {
                type: "stack", gap: 4, width: settings.store.maintainHorizontal ? 300 : undefined,
                children: [
                    {
                        type: "row", gap: 4, align: "center", children: [
                            { type: "text", text: job?.status || (error ? "Transcription Error" : "Transcription"), size: 13 },
                            ...(text ? [{ type: "button" as const, id: "copy", label: "Copy Text", action: "copy", size: "small" as const }] : []),
                            { type: "button", id: "close", label: "×", tooltip: "Close", action: "close", size: "small" },
                        ],
                    },
                    { type: "text", text: text ? formatTranscript(text, timed.has(message.id)) : job?.partial || error || "Transcribing in progress...", size: 13 },
                    ...(text && timestamp.test(text) ? [{
                        type: "button" as const, id: "timestamps", label: timed.has(message.id) ? "Hide Timestamps" : "Show Timestamps",
                        action: "timestamps", size: "small" as const,
                    }] : []),
                    ...(error ? [{ type: "button" as const, id: "retry", label: "Retry", action: "retry", size: "small" as const }] : []),
                ],
            };
        }, undefined, ({ channelId, messageId, action }) => {
            if (!channelId || !messageId) return;
            if (action === "timestamps") {
                if (!timed.delete(messageId)) timed.add(messageId);
                refreshMessageAccessories(messageId);
                return;
            }
            if (action === "close" || action === "retry") {
                timed.delete(messageId);
                if (pending?.messageId === messageId) return cancelPending();
                opened.delete(messageId);
                refreshMessageAccessories(messageId);
                if (action === "retry") void handleTranscribeClick({ channelId, messageId });
                return;
            }
            if (action !== "copy") return;
            const message = MessageStore.getMessage(channelId, messageId);
            const att = findVoiceAttachment(message);
            if (!message || !att) return;
            const text = transcript(message.id, att.url);
            if (text && copyToClipboard?.(formatTranscript(text, timed.has(messageId)))) showToast?.("Copied transcription to clipboard.", "success");
        });
    },

    gateway: {
        "equicord:transcribe-voice": handleTranscribeClick,
        "equicord:voice-transcript"({ id, text, error, status, partial, cancelled }: {
            id: string; text?: string; error?: string; status?: string; partial?: string; cancelled?: boolean;
        }) {
            if (!running || !pending || pending.id !== id) return;
            const { messageId, key, options, progress, retry } = pending;
            if (status || partial) {
                if (status) pending.status = status;
                if (partial) pending.partial = formatTranscript(partial, false);
                progress?.update({ body: pending.partial
                    ? { type: "scroll", maxHeight: 420, children: [{ type: "text", text: pending.partial }] }
                    : { type: "text", text: pending.status } });
                if (opened.has(messageId)) refreshMessageAccessories(messageId);
                return;
            }
            pending = undefined;
            progress?.close();
            if (cancelled) {
                if (opened.delete(messageId)) refreshMessageAccessories(messageId);
                return;
            }
            if (!text?.trim()) {
                const reason = error || "No speech detected.";
                if (options) {
                    confirmAction({ title: "Transcription Error", body: reason, confirmText: "Retry", onConfirm: () => retry() });
                } else {
                    failure = { key, error: reason };
                    refreshMessageAccessories(messageId);
                }
                return;
            }
            Storage.set(CACHE_KEY, { ...getCache(), [key]: text });
            if (options || key === cacheKey(messageId)) displayTranscript(messageId, text, options);
        },
    },

    messagePopoverButton: {
        icon: "icons/Transcript.svg",
        render(message) {
            if (hasVoicePlayerButton?.() && (Number(message.flags) & IS_VOICE_MESSAGE)) return null;
            if (!findVoiceAttachment(message)) return null;
            return { icon: "icons/Transcript.svg", label: settings.store.translate ? "Translate Voice Message" : "Voice Transcript", onClick: handleTranscribeClick };
        },
    },

    stop() {
        running = false;
        cancelPending();
        failure = undefined;
        opened.clear();
        timed.clear();
        removeMessageAccessory("VoiceMessageTranscriber");
    },
});
