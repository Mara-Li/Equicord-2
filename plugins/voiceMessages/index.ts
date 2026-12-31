import { addContextMenuItem } from "@api/ContextMenu";
import { pickFiles } from "@api/Files";
import { isPluginEnabled } from "@api/PluginManager";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, Settings } from "@api/Settings";
import { ChannelStore, PermissionStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { Devs, PermissionsBits } from "@utils/constants";
import { openModal } from "@utils/modal";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";
import { DISCORD_EPOCH } from "../shared/snowflake";

const settings = definePluginSettings({
    noiseSuppression: {
        type: OptionType.BOOLEAN,
        description: "Noise Suppression",
        default: true,
    },
    echoCancellation: {
        type: OptionType.BOOLEAN,
        description: "Echo Cancellation",
        default: true,
    },
});

let generation = 0;

let removeMenu: (() => void) | null = null;
let activePreviewModal: Equicord.CustomModalHandle | null = null;

definePlugin({
    name: "VoiceMessages",
    description: "Send audio files as voice messages from the attachment menu.",
    tags: ["Voice"],
    authors: [Devs.Ven, Devs.Vap, Devs.Nickyux],
    isVencord: true,
    isModified: true,
    settings,

    start() {
        removeMenu = addContextMenuItem("channel-attach", {
            icon: "icons/Microphone.svg",
            id: "vc-send-vmsg",
            label: "Send Voice Message",
            render({ channelId }) {
                const ch = channelId ? ChannelStore.getChannel(channelId) : undefined;
                return ch?.guild_id && !(PermissionStore.can(PermissionsBits.SEND_VOICE_MESSAGES, ch) && PermissionStore.can(PermissionsBits.SEND_MESSAGES, ch)) ? null : {};
            },
            onClick(event) {
                const ch = event.channelId ? ChannelStore.getChannel(event.channelId) : undefined;
                if (ch?.guild_id && !(PermissionStore.can(PermissionsBits.SEND_VOICE_MESSAGES, ch) && PermissionStore.can(PermissionsBits.SEND_MESSAGES, ch))) return;
                const channelId = event.channelId;
                const userId = UserStore.getCurrentUser()?.id;
                if (!channelId || !userId) return;
                activePreviewModal?.close();
                activePreviewModal = null;
                const token = ++generation;
                const current = () => generation === token && SelectedChannelStore.getChannelId() === channelId
                    && UserStore.getCurrentUser()?.id === userId;
                let picked: { bytes: Uint8Array; duration: number; waveform: string; } | undefined;
                let preview: Equicord.AudioPlayer | undefined;
                let playing = false;
                let busy = false;
                function refresh() {
                    if (!current()) return;
                    modal.update({
                        footer: [
                            { label: "Upload File", action: "choose" },
                            ...(preview ? [{ label: playing ? "Pause" : "Play", action: "preview" }] : []),
                            { label: "Send", variant: "primary", action: "send", disabled: !picked },
                        ],
                    });
                }
                const modal = openModal({
                    title: "Voice Message",
                    size: "sm",
                    body: { type: "text", text: "Preview" },
                    footer: [{ label: "Upload File", action: "choose" }, { label: "Send", variant: "primary", action: "send", disabled: true }],
                    async onAction(action) {
                        if (!current() || busy) return;
                        if (action === "preview" && preview) {
                            if (playing) preview.pause();
                            else preview.play();
                            playing = !playing;
                            refresh();
                            return;
                        }
                        if (action.startsWith("seek:") && preview && picked) {
                            const fraction = Number(action.slice(5));
                            if (fraction >= 0 && fraction < 1) preview.seek(fraction * picked.duration);
                            return;
                        }
                        if (action === "choose") {
                            busy = true;
                            preview?.pause();
                            playing = false;
                            try {
                                const file = (await pickFiles({ accept: ".ogg,.opus,.wav,.mp3,.flac,.m4a,.aac,.webm", audio: true }))?.[0];
                                if (!file || !current()) return;
                                const { bytes, name, audio } = file;
                                const decoder = new TextDecoder();
                                const opus = decoder.decode(bytes.subarray(0, 4)) === "OggS"
                                    && decoder.decode(bytes.subarray(28, 36)) === "OpusHead";
                                let duration = audio?.duration;
                                if (opus) {
                                    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
                                    let skip = 0;
                                    let serial = 0;
                                    let samples = 0;
                                    for (let offset = 0; offset < bytes.length;) {
                                        if (decoder.decode(bytes.subarray(offset, offset + 4)) !== "OggS" || bytes[offset + 4] !== 0) throw new Error();
                                        const segments = view.getUint8(offset + 26);
                                        const body = offset + 27 + segments;
                                        let end = body;
                                        for (let i = offset + 27; i < body; i++) end += view.getUint8(i);
                                        if (end > bytes.length) throw new Error();
                                        if (offset === 0) {
                                            if (end - body < 19 || decoder.decode(bytes.subarray(body, body + 8)) !== "OpusHead") throw new Error();
                                            skip = view.getUint16(body + 10, true);
                                            serial = view.getUint32(offset + 14, true);
                                        }
                                        if (view.getUint32(offset + 14, true) !== serial) throw new Error();
                                        if (end === bytes.length && (bytes[offset + 5] & 4)) {
                                            samples = Number(view.getBigUint64(offset + 6, true)) - skip;
                                        }
                                        offset = end;
                                    }
                                    if (!Number.isSafeInteger(samples) || samples <= 0) throw new Error();
                                    duration ??= samples / 48000;
                                }
                                if (!duration) throw new Error();
                                preview?.delete();
                                preview = file.preview?.({
                                    onEnded() {
                                        playing = false;
                                        refresh();
                                    },
                                    onError() {
                                        if (!current()) return;
                                        playing = false;
                                        refresh();
                                        showToast?.("Could not play this file.", "danger");
                                    },
                                });
                                picked = { bytes, duration, waveform: audio?.waveform ?? "AAAAAAAAAAAA" };
                                const children: Equicord.UiNode[] = [{ type: "text", text: name + " (" + duration.toFixed(1) + " s)" }];
                                if (audio) {
                                    const bins = atob(audio.waveform);
                                    const count = Math.min(64, bins.length);
                                    const bars: Equicord.UiNode[] = [];
                                    for (let i = 0; i < count; i++) {
                                        let peak = 0;
                                        for (let j = Math.floor(i * bins.length / count); j < Math.floor((i + 1) * bins.length / count); j++) {
                                            peak = Math.max(peak, bins.charCodeAt(j));
                                        }
                                        bars.push({
                                            type: "stack", height: 36, width: 4, align: "center", justify: "center",
                                            action: "seek:" + i / count,
                                            children: [{ type: "stack", width: 3, height: Math.max(3, 32 * peak / 255), radius: 2, background: "brand", children: [] }],
                                        });
                                    }
                                    children.push({ type: "row", gap: 0, justify: "center", children: bars });
                                }
                                if (!opus) children.push({ type: "text", text: "Only Ogg Opus voice messages are playable on iOS." });
                                modal.update({ body: { type: "stack", gap: 8, children } });
                            } catch {
                                if (current()) showToast?.("Could not decode this file. Choose an Ogg Opus file or install FFmpeg for other formats.", "danger");
                            } finally {
                                busy = false;
                                refresh();
                            }
                            return;
                        }
                        if (action !== "send" || !picked) return;
                        const channel = ChannelStore.getChannel(channelId);
                        if (!channel || (channel.guild_id && !(PermissionStore.can(PermissionsBits.SEND_VOICE_MESSAGES, channel) && PermissionStore.can(PermissionsBits.SEND_MESSAGES, channel)))) return;
                        const { bytes, duration, waveform } = picked;
                        let flags = 1 << 13;
                        if (isPluginEnabled("SilentMessageToggle") && Settings.uiElements.chatBarButtons.SilentMessageToggle?.enabled !== false) {
                            const toggle = Settings.plugins.SilentMessageToggle;
                            if (toggle?.silent) {
                                flags |= 1 << 12;
                                if (toggle.autoDisable !== false) toggle.silent = false;
                            }
                        }
                        const filename = "voice-message.ogg";
                        const path = "/channels/" + channelId;
                        busy = true;
                        playing = false;
                        preview?.stop();
                        modal.update({ footer: [{ label: "Uploading", action, disabled: true }] });
                        try {
                            const reservation = await RestAPI.post({
                                url: path + "/attachments",
                                body: { files: [{ id: "0", filename, file_size: bytes.length, original_content_type: "audio/ogg" }] },
                            });
                            if (!current()) return;
                            const slot = reservation.body?.attachments?.[0];
                            if (!reservation.ok || !slot?.upload_url || !slot.upload_filename) throw new Error();
                            const uploaded = await fetch(slot.upload_url, { method: "PUT", body: bytes });
                            if (!current()) return;
                            if (!uploaded.ok) throw new Error();
                            const sent = await RestAPI.post({
                                url: path + "/messages",
                                body: {
                                    flags, channel_id: channelId, content: "",
                                    nonce: String((BigInt(Date.now()) - DISCORD_EPOCH) << 22n),
                                    sticker_ids: [], type: 0, message_reference: null,
                                    attachments: [{ id: "0", filename, uploaded_filename: slot.upload_filename, duration_secs: duration, waveform }],
                                },
                            });
                            if (!sent.ok) throw new Error();
                            if (current()) modal.close();
                        } catch {
                            if (current()) showToast?.("Could not send the voice message.", "danger");
                        } finally {
                            busy = false;
                            refresh();
                        }
                    },
                    onClose() {
                        preview?.delete();
                        if (token !== generation) return;
                        generation++;
                        activePreviewModal = null;
                    },
                });
                if (modal.native) activePreviewModal = modal;
            },
        });
    },

    stop() {
        generation++;
        activePreviewModal?.close();
        activePreviewModal = null;
        removeMenu?.();
        removeMenu = null;
    },
});
