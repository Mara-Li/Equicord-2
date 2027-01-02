import { updateMessage } from "@api/MessageUpdater";
import { MessageStore, SelectedChannelStore, WindowStore } from "@api/Stores";
import { definePluginSettings } from "@api/Settings";
import { Devs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    originalImagesInChat: {
        type: OptionType.BOOLEAN,
        description: "Load originals in chat. Animations keep playing when Discord loses focus and may cause lag.",
        default: false,
        onChange() { refresh(); },
    },
});

const PIXEL_LIMIT = 2000 * 1200;
const paused = new Map<string, { source: string; frozen: string; }>();
let focused = true;
let timer: ReturnType<typeof setInterval> | undefined;

function upgradeImageUrl(rawUrl: unknown, width?: number, height?: number, path?: string): string | null {
    if (typeof rawUrl !== "string" || !rawUrl.startsWith("https://")) return null;
    try {
        const previous = path && paused.get(path);
        const source = previous && previous.frozen === rawUrl ? previous.source : rawUrl;
        const url = new URL(source);
        if (!["media.discordapp.net", "cdn.discordapp.com"].includes(url.hostname) || !url.pathname.startsWith("/attachments/")) return null;
        const freeze = path && !focused && !settings.store.originalImagesInChat &&
            url.searchParams.get("animated") !== "false" && /\.(?:gif|webp|a?png|avif)$/i.test(url.pathname);
        if (url.searchParams.get("animated") !== "false") url.searchParams.set("animated", freeze ? "false" : "true");
        if (url.searchParams.get("animated") === "false" && /\.gif$/i.test(url.pathname)) url.searchParams.set("format", "webp");
        url.hostname = settings.store.originalImagesInChat ? "cdn.discordapp.com" : "media.discordapp.net";
        if (settings.store.originalImagesInChat) {
            url.searchParams.delete("width");
            url.searchParams.delete("height");
            url.searchParams.delete("quality");
        } else if (typeof width === "number" && typeof height === "number" && width > 0 && height > 0) {
            const pixels = width * height;
            if (pixels <= PIXEL_LIMIT) {
                url.searchParams.delete("width");
                url.searchParams.delete("height");
                url.searchParams.set("quality", "lossless");
            } else {
                const scale = Math.sqrt(pixels / PIXEL_LIMIT);
                url.searchParams.set("width", String(Math.round(width / scale)));
                url.searchParams.set("height", String(Math.round(height / scale)));
            }
        }
        const next = url.toString();
        if (path) {
            if (!freeze) paused.delete(path);
            else if (!previous && paused.size >= 2048) return null;
            else paused.set(path, { source, frozen: next });
        }
        return next;
    } catch {
        return null;
    }
}

function isImage(media: Record<string, any>) {
    return typeof media.content_type === "string"
        ? media.content_type.startsWith("image/")
        : /\.(a?png|jpe?g|gif|webp|avif)(?:$|\?)/i.test(media.filename ?? media.url ?? media.proxy_url ?? "");
}

function upgradeMedia(media: Record<string, any> | undefined, path?: string) {
    if (!media?.proxy_url || (typeof media.content_type === "string" && !media.content_type.startsWith("image/"))) return;
    const next = upgradeImageUrl(media.proxy_url, media.width, media.height, path);
    if (next && next !== media.proxy_url) return { ...media, proxy_url: next };
}

function imagePatch(msg: Record<string, any>, path?: string) {
    if (!msg || typeof msg !== "object") return;
    const patch: Record<string, any> = {};
    if (Array.isArray(msg.attachments)) {
        for (const [index, att] of msg.attachments.entries()) {
            if (!att || !isImage(att)) continue;
            const next = upgradeMedia(att, path && `${path}/a/${att.id ?? index}`);
            if (next) {
                patch.attachments ??= [...msg.attachments];
                patch.attachments[index] = next;
            }
        }
    }
    if (Array.isArray(msg.embeds)) {
        for (const [index, embed] of msg.embeds.entries()) {
            for (const key of ["image", "thumbnail"]) {
                const next = upgradeMedia(embed?.[key], path && `${path}/e/${index}/${key}`);
                if (!next) continue;
                patch.embeds ??= [...msg.embeds];
                patch.embeds[index] = { ...patch.embeds[index], [key]: next };
            }
            if (!Array.isArray(embed?.images)) continue;
            let images;
            for (const [i, media] of embed.images.entries()) {
                const next = upgradeMedia(media, path && `${path}/e/${index}/${i}`);
                if (!next) continue;
                images ??= [...embed.images];
                images[i] = next;
            }
            if (images) {
                patch.embeds ??= [...msg.embeds];
                patch.embeds[index] = { ...patch.embeds[index], images };
            }
        }
    }
    for (const key of ["media", "file"]) {
        if (!msg[key] || !isImage(msg[key])) continue;
        const media = upgradeMedia(msg[key], path && `${path}/${key}`);
        if (media) patch[key] = media;
    }
    for (const key of ["components", "items"]) {
        if (!Array.isArray(msg[key])) continue;
        for (const [index, child] of msg[key].entries()) {
            const changes = imagePatch(child, path && `${path}/${key}/${index}`);
            if (!changes) continue;
            patch[key] ??= [...msg[key]];
            patch[key][index] = { ...child, ...changes };
        }
    }
    if (msg.accessory?.media) {
        const changes = imagePatch(msg.accessory, path && `${path}/accessory`);
        if (changes) patch.accessory = { ...msg.accessory, ...changes };
    }
    if (msg.referenced_message && typeof msg.referenced_message === "object") {
        const changes = imagePatch(msg.referenced_message, path && `${path}/reply`);
        if (changes) patch.referenced_message = { ...msg.referenced_message, ...changes };
    }
    if (Array.isArray(msg.message_snapshots)) {
        for (const [index, snap] of msg.message_snapshots.entries()) {
            const changes = imagePatch(snap?.message, path && `${path}/s/${index}`);
            if (!changes) continue;
            patch.message_snapshots ??= [...msg.message_snapshots];
            patch.message_snapshots[index] = { ...snap, message: { ...snap.message, ...changes } };
        }
    }
    if (Object.keys(patch).length) return patch;
}

function refresh(channelId?: string) {
    const channels = new Set([channelId || SelectedChannelStore.getChannelId()]);
    if (!channelId) {
        for (const path of paused.keys()) channels.add(path.split("/", 1)[0]);
    }
    for (const id of channels) {
        if (!id) continue;
        for (const message of MessageStore.getMessages(id, 256)) {
            const patch = imagePatch(message, `${id}/${message.id}`);
            if (patch) updateMessage(id, message.id, patch);
        }
    }
    if (!channelId && (focused || settings.store.originalImagesInChat)) paused.clear();
}

function upgradeMessage(message: Record<string, any>) {
    const patch = imagePatch(message);
    if (patch) return { ...message, ...patch };
}

definePlugin({
    name: "FixImagesQuality",
    description: "Improves quality of images by loading them at their original resolution",
    authors: [Devs.Nuckyz, Devs.Ven],
    isVencord: true,
    tags: ["Media", "Appearance"],
    settings,

    start() {
        focused = WindowStore.isFocused();
        timer = setInterval(() => {
            const next = WindowStore.isFocused();
            if (next === focused) return;
            focused = next;
            if (!settings.store.originalImagesInChat || paused.size) refresh();
        }, 250);
    },

    stop() {
        if (timer != null) clearInterval(timer);
        focused = true;
        if (paused.size) refresh();
    },

    gateway: {
        READY() { paused.clear(); },
        "equicord:messages-loaded"({ channelId }: { channelId: string; }) {
            refresh(channelId);
        },
        "equicord:channel-select"({ channelId }: { channelId: string; }) {
            if (!focused && !settings.store.originalImagesInChat) refresh(channelId);
        },
    },
    gatewayBefore: {
        MESSAGE_CREATE: upgradeMessage,
        MESSAGE_UPDATE: upgradeMessage,
    },

    renderMessageAccessory({ message, channelId, messageId }) {
        const patch = imagePatch(message, `${channelId}/${messageId}`);
        if (patch) updateMessage(channelId, messageId, patch);
        return null;
    },
});
