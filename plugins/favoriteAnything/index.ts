import { addContextMenuItem } from "@api/ContextMenu";
import * as DataStore from "@api/DataStore";
import { addExpressionPickerButton, updateExpressionPickerButton } from "@api/ExpressionPicker";
import { addMessageAccessory, refreshMessageAccessories, removeMessageAccessory } from "@api/MessageAccessories";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, migratePluginSettings } from "@api/Settings";
import { ChannelStore, FrecencyStore, PermissionStore, SelectedChannelStore } from "@api/Stores";
import { Devs, PermissionsBits } from "@utils/constants";
import { imageTarget } from "@utils/imageActions";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";
import { deflateSync, inflateSync } from "fflate";
import { getContextMessage } from "../viewRaw/messageContext";

const STORE_KEY = "FavoriteAnything_items";
const PICKER_ID = "favourite-anything";
const EXPIRY_THRESHOLD_MS = 60 * 60 * 1000;
const DISCORD_CDN_HOSTS = new Set([
    "cdn.discordapp.com",
    "media.discordapp.net",
    "images-ext-1.discordapp.net",
    "images-ext-2.discordapp.net",
]);

async function refreshDiscordUrls(urls: string[]): Promise<void> {
    const originals = new Map<string, string[]>();
    for (const raw of urls) {
        const url = URL.parse(raw);
        if (!url || url.protocol !== "https:" || !DISCORD_CDN_HOSTS.has(url.host) || !/^\/(?:ephemeral-)?attachments\//.test(url.pathname)) continue;
        const expiry = parseInt(url.searchParams.get("ex") ?? "", 16) * 1000;
        if (expiry - EXPIRY_THRESHOLD_MS >= Date.now()) continue;
        const clean = url.origin + url.pathname;
        const group = originals.get(clean);
        if (group) group.push(raw);
        else originals.set(clean, [raw]);
    }
    const map = new Map<string, string>();
    const toRefresh = [...originals.keys()];
    const runId = currentRunId;
    for (let i = 0; i < toRefresh.length; i += 50) {
        const batch = toRefresh.slice(i, i + 50);
        const res = await RestAPI.post<{ refreshed_urls?: { original: string; refreshed?: string | null; }[]; }>({
            url: "/attachments/refresh-urls",
            body: { attachment_urls: batch },
        }).catch(() => null);
        if (!active || runId !== currentRunId) return;
        if (!res?.ok || !Array.isArray(res.body?.refreshed_urls)) continue;
        for (const entry of res.body.refreshed_urls) {
            if (!entry?.refreshed || !batch.includes(entry.original)) continue;
            const signed = URL.parse(entry.refreshed);
            if (!signed || signed.origin + signed.pathname !== entry.original) continue;
            for (const raw of originals.get(entry.original) ?? []) map.set(raw, entry.refreshed);
        }
    }
    if (!map.size) return;
    let updated = false;
    let local = false;
    for (const fav of favorites) {
        const url = map.get(fav.url) ?? fav.url;
        const preview = fav.preview && (map.get(fav.preview) ?? fav.preview);
        if (url === fav.url && preview === fav.preview) continue;
        fav.url = url;
        fav.preview = preview;
        updated = true;
        if (!fav.syncedUrl) local = true;
    }
    if (local) persistFavorites();
    else if (updated) publishFavorites();
}

interface FavoriteEntry {
    url: string;
    filename: string;
    size?: number;
    contentType?: string;
    kind?: "emoji" | "sticker" | "file";
    format?: 1 | 2;
    width?: number;
    height?: number;
    preview?: string;
    stickerId?: string;
    attachmentId?: string;
    syncedUrl?: string;
    title?: string;
    description?: string;
}

function readFavorites(settings: Equicord.FrecencySettings) {
    const synced: FavoriteEntry[] = [];
    for (const [key, item] of Object.entries(settings.favoriteGifs.gifs).sort(([, a], [, b]) => b.order - a.order)) {
        const url = URL.parse(key);
        if (!url || url.protocol !== "https:") continue;
        if (item.format === 1 || item.format === 2) {
            if (/\.gif$/i.test(url.pathname) || !item.src.startsWith("https://")) continue;
            synced.push({
                url: key, syncedUrl: key, filename: filenameFromUrl(key), preview: item.src,
                format: item.format, width: item.width, height: item.height,
            });
            continue;
        }
        if (item.format !== 0 || !DISCORD_CDN_HOSTS.has(url.host) || !/^\/(?:ephemeral-)?attachments\//.test(url.pathname)) continue;
        const hash = item.src.indexOf("#");
        if (hash < 0 || item.src.length > 4096) continue;
        try {
            const raw = item.src.slice(hash + 1).replaceAll("-", "+").replaceAll("_", "/");
            const bytes = Uint8Array.fromBase64(raw.padEnd(Math.ceil(raw.length / 4) * 4, "="));
            const data = inflateSync(bytes, { out: new Uint8Array(16384) });
            const [type, fields] = JSON.parse(new TextDecoder().decode(data));
            if (type !== 0 || !Array.isArray(fields)) continue;
            const [attachmentId, filename, size, path, contentType, title, description] = fields;
            if (path !== url.pathname || typeof filename !== "string") continue;
            synced.push({
                kind: "file", url: key, syncedUrl: key, filename, attachmentId,
                size: typeof size === "number" ? size : undefined,
                contentType: typeof contentType === "string" ? contentType : undefined,
                title: typeof title === "string" ? title : undefined,
                description: typeof description === "string" ? description : undefined,
                preview: item.src.slice(0, hash),
            });
        } catch {
            continue;
        }
    }
    favorites = [...synced, ...favorites.filter(entry => !entry.syncedUrl)];
    publishFavorites();
}

let favorites: FavoriteEntry[] = [];
const embedButtons = new Map<string, Map<string, FavoriteEntry>>();
let buttonId = 0;
let active = false;
let currentRunId = 0;
const cleanups: (() => void)[] = [];

const settings = definePluginSettings({
    uploadMedia: {
        type: OptionType.BOOLEAN,
        default: false,
        description: "Upload Discord images and videos from the picker as files instead of sending links.",
    },
    localThumbnails: {
        type: OptionType.BOOLEAN,
        default: false,
        description: "Generate file thumbnails locally instead of using an external service (placeholder.nin0.dev). Not compatible with mobile. Toggling this option will not affect existing favorites.",
    },
});

migratePluginSettings("FavoriteAnything", "FavouriteAnything");

function fileSize(size = 0) {
    const unit = Math.min(3, Math.floor(Math.log2(Math.max(1, size)) / 10));
    return `${Number((size / 1024 ** unit).toFixed(1))} ${["B", "KB", "MB", "GB"][unit]}`;
}

function filenameFromUrl(url: string): string {
    const parsed = URL.parse(url);
    const segment = parsed?.pathname.split("/").filter(Boolean).pop();
    if (!segment) return url;
    try {
        return decodeURIComponent(segment);
    } catch {
        return segment;
    }
}

function persistFavorites(): void {
    void DataStore.set(STORE_KEY, favorites.filter(entry => !entry.syncedUrl));
    publishFavorites();
}

const IS_ANIMATED = 1 << 5;

function isAnimated(item: Record<string, any>) {
    return item.animated || item.srcIsAnimated || item.content_type === "image/gif"
        || /\.gif(?:[?#]|$)/i.test(item.url) || /\.gif(?:[?#]|$)/i.test(item.proxy_url ?? item.proxyURL);
}

function extractEntries(rawMsg: Record<string, any> | undefined, attachmentId?: string): FavoriteEntry[] {
    const msg = rawMsg?.message_snapshots?.[0]?.message ?? rawMsg;
    if (!msg) return [];
    const found: FavoriteEntry[] = [];
    const seen = new Set<string>();
    const add = (url: unknown, filename?: unknown, fields: Partial<FavoriteEntry> = {}) => {
        if (typeof url !== "string" || !url) return;
        const entry: FavoriteEntry = {
            ...fields,
            url,
            filename: typeof filename === "string" && filename ? filename : filenameFromUrl(url),
        };
        const id = entryKey(entry);
        if (seen.has(id)) return;
        seen.add(id);
        found.push(entry);
    };

    function addAttachment(a: Record<string, any>) {
        if (!a || (a.flags & IS_ANIMATED) || isAnimated(a)) return;
        const file = !/^(?:image|video)\//.test(a?.content_type ?? "") && !/\.(?:avif|jpe?g|png|webp|webm|mp4)$/i.test(a?.filename);
        add(a?.url || a?.proxy_url, a?.filename, {
            attachmentId: file ? a?.id : undefined,
            format: file ? undefined : a?.content_type?.startsWith("video/") || /\.(?:webm|mp4)$/i.test(a?.filename) ? 2 : 1,
            width: a?.width,
            height: a?.height,
            title: a?.title,
            description: a?.description,
            size: typeof a?.size === "number" ? a.size : undefined,
            contentType: typeof a?.content_type === "string" ? a.content_type : undefined,
            preview: a?.proxy_url ?? a?.placeholder_url,
        });
    }
    for (const a of msg.attachments ?? []) {
        if (!attachmentId || String(a?.id) === attachmentId) addAttachment(a);
    }
    if (attachmentId) return found;
    for (const e of msg.embeds ?? []) {
        if (!e || e.type === "gifv") continue;
        if (e.video) {
            const proxy = e.video.proxy_url ?? e.video.proxyURL;
            const preview = proxy ?? e.thumbnail?.proxy_url ?? e.thumbnail?.proxyURL ?? e.video.url;
            add(proxy ? e.video.url : e.url ?? e.video.url, e.title, {
                preview, format: proxy ? 2 : 1, width: e.video.width, height: e.video.height,
            });
            continue;
        }
        for (const image of Array.isArray(e.images) && e.images.length ? e.images : [e.image]) {
            if (!image?.url || isAnimated(image)) continue;
            add(image.url, e.title, {
                preview: image.proxy_url ?? image.proxyURL, format: 1, width: image.width, height: image.height,
            });
        }
    }
    for (const sticker of msg.sticker_items ?? msg.stickers ?? []) {
        if (typeof sticker?.id !== "string" || !/^\d+$/.test(sticker.id)) continue;
        const extension = sticker.format_type === 4 ? "gif" : sticker.format_type === 3 ? "json" : "png";
        add(`https://cdn.discordapp.com/stickers/${sticker.id}.${extension}`, sticker.name, {
            kind: "sticker",
            stickerId: sticker.id,
        });
    }
    if (typeof msg.content === "string") {
        for (const match of msg.content.matchAll(/<(a?):([\w]+):(\d+)>/g)) {
            add(match[0], match[2], {
                kind: "emoji",
                preview: `https://cdn.discordapp.com/emojis/${match[3]}.${match[1] ? "gif" : "png"}`,
            });
        }
        const text = msg.content.replace(/<a?:\w+:\d+>/g, "");
        const emoji = /(?:[\p{Regional_Indicator}]{2}|[0-9#*]\uFE0F?\u20E3|\p{Extended_Pictographic}\uFE0F?\p{Emoji_Modifier}?(?:\u200D\p{Extended_Pictographic}\uFE0F?\p{Emoji_Modifier}?)*)/gu;
        for (const match of text.matchAll(emoji)) add(match[0], match[0], { kind: "emoji" });
    }
    const visitComponents = (nodes: any[]) => {
        for (const c of nodes) {
            if (!c || typeof c !== "object") continue;
            // Components V2 File (type 13) / Media Gallery (type 12)
            if (c.file?.url) addAttachment({
                ...c.file, id: c.id, filename: c.name || c.file.filename, size: c.size, description: c.description,
            });
            if (c.media?.url && !isAnimated(c.media)) add(c.media.url, c.description, {
                preview: c.media.proxy_url, width: c.media.width, height: c.media.height,
                format: c.media.content_type?.startsWith("video/") ? 2 : 1,
            });
            if (Array.isArray(c.items)) visitComponents(c.items);
            if (Array.isArray(c.components)) visitComponents(c.components);
        }
    };
    if (Array.isArray(msg.components)) visitComponents(msg.components);

    return found;
}

let changes = Promise.resolve();

function toggleFavorites(items: FavoriteEntry[], messageId?: string) {
    if (!items.length) return;
    const run = currentRunId;
    changes = changes.then(async () => {
        if (!active || run !== currentRunId) return;
        const existing = new Map(favorites.map(entry => [entryKey(entry), entry]));
        const remove = items.every(item => existing.has(entryKey(item)));
        for (const item of items) {
            let local = false;
            const key = entryKey(item);
            const previous = existing.get(key);
            if (previous && !remove) continue;
            const url = URL.parse(item.url);
            if (remove && previous?.syncedUrl) {
                await FrecencyStore.setFavoriteGif({ url: previous.syncedUrl, src: "", width: 0, height: 0, format: 0, favorite: false });
            } else if (!remove && item.format && url?.protocol === "https:") {
                await FrecencyStore.setFavoriteGif({
                    url: item.url, src: item.preview || item.url, format: item.format,
                    width: item.width || 160, height: item.height || 55, favorite: true,
                });
                item.syncedUrl = item.url;
            } else if (!remove && item.attachmentId && url?.protocol === "https:" && DISCORD_CDN_HOSTS.has(url.host)
                && /^\/(?:ephemeral-)?attachments\//.test(url.pathname)) {
                const name = (item.title?.trim() || item.filename).slice(0, 50);
                const size = fileSize(item.size);
                let thumbnail;
                if (!settings.store.localThumbnails) {
                    const base = new URL("https://placeholder.nin0.dev/image");
                    base.searchParams.set("name", name);
                    base.searchParams.set("subtitle", size);
                    const result = await RestAPI.post({ url: "/unfurler/embed-urls", body: { urls: [base.href] } }).catch(() => null);
                    const proxy = result?.body?.embeds?.[0]?.thumbnail?.proxy_url;
                    if (typeof proxy === "string" && proxy.startsWith("https://")) thumbnail = proxy.split("#")[0];
                }
                if (!thumbnail) {
                    const text = name.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
                    const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="320" height="110"><rect width="100%" height="100%" rx="10" fill="#242429"/><g font-family="sans-serif"><text x="16" y="48" fill="white" font-size="18">${text}</text><text x="16" y="78" fill="#bbb" font-size="14">${size}</text></g></svg>`;
                    thumbnail = "data:image/svg+xml," + encodeURIComponent(svg);
                }
                const fields = [item.attachmentId, item.filename, item.size ?? 0, url.pathname, item.contentType ?? "", item.title, item.description];
                const data = new TextEncoder().encode(JSON.stringify([0, fields]));
                if (data.length > 16384) throw new Error("File metadata too large.");
                const hash = deflateSync(data).toBase64().replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
                if (!active || run !== currentRunId) return;
                await FrecencyStore.setFavoriteGif({
                    url: item.url, src: thumbnail + "#" + hash, width: 160, height: 55, format: 0, favorite: true,
                });
                item.syncedUrl = item.url;
                item.kind = "file";
                item.preview = thumbnail;
            } else {
                local = true;
            }
            if (!active || run !== currentRunId) return;
            favorites = favorites.filter(f => entryKey(f) !== key);
            if (!remove) favorites.unshift(item);
            if (local) persistFavorites();
            else publishFavorites();
        }
        refreshMessageAccessories(messageId);
    }).catch(() => {
        if (active && run === currentRunId) showToast?.("Could not update favorites.", "critical");
    });
    return changes;
}

function entryKey(entry: FavoriteEntry): string {
    const url = URL.parse(entry.url);
    if (!url || !DISCORD_CDN_HOSTS.has(url.hostname)) return entry.url;
    for (const key of ["ex", "is", "hm"]) url.searchParams.delete(key);
    return url.href;
}

function entryKind(entry: FavoriteEntry): "emoji" | "sticker" | "gif" | "file" {
    if (entry.kind) return entry.kind;
    const url = URL.parse(entry.url);
    if (url && DISCORD_CDN_HOSTS.has(url.hostname)) {
        if (url.pathname.startsWith("/emojis/")) return "emoji";
        if (url.pathname.startsWith("/stickers/")) return "sticker";
    }
    return "gif";
}

function previewSource(entry: FavoriteEntry): string | undefined {
    const url = URL.parse(entry.preview ?? entry.url);
    if (!url || url.protocol !== "https:") return;
    if (entry.format === 2) return;
    if (entry.syncedUrl && entry.preview) return url.href;
    if (/\.(?:avif|gif|jpe?g|png|webp)$/i.test(url.pathname)
        || (entry.preview === undefined && entry.contentType?.startsWith("image/"))) return url.href;
}

function publishFavorites(): void {
    updateExpressionPickerButton(PICKER_ID, {
        items: favorites.map(entry => ({
            id: entryKey(entry),
            url: entry.url,
            kind: entryKind(entry),
            label: entry.title?.trim() || entry.filename,
            fileSize: entry.kind === "file" ? fileSize(entry.size) : undefined,
            src: previewSource(entry),
            unicode: entryKind(entry) === "emoji" && !entry.preview && !URL.parse(entry.url) ? entry.url : undefined,
            lottieId: entryKind(entry) === "sticker"
                ? URL.parse(entry.url)?.pathname.match(/^\/stickers\/(\d+)\.json$/)?.[1]
                : undefined,
            video: entry.format === 2 || /\.(?:mp4|webm)(?:[?#]|$)/i.test(entry.preview ?? entry.url) ? entry.preview ?? entry.url : undefined,
        })),
    });
}

async function onPickerAction(event: Equicord.UiClickEvent): Promise<void> {
    const action = event.action ?? "";
    if (action === "open") {
        const run = currentRunId;
        const synced = await FrecencyStore.load().catch(() => null);
        if (!active || run !== currentRunId) return;
        if (synced) readFavorites(synced);
        const pending = favorites.flatMap(entry => [entry.url, entry.preview].filter((url): url is string => Boolean(url)));
        await refreshDiscordUrls([...new Set(pending)]);
        return;
    }
    const split = action.indexOf(":");
    if (split < 0) return;
    const id = action.slice(split + 1);
    const target = favorites.find(entry => entryKey(entry) === id);
    if (!target) return;
    if (action.startsWith("remove:")) {
        await toggleFavorites([target]);
    } else if (action.startsWith("pick:") && event.channelId && event.channelId !== "0") {
        const channel = ChannelStore.getChannel(event.channelId);
        if (!channel) return;
        const dm = channel.type === 1 || channel.type === 3;
        const canUpload = dm || PermissionStore.can(PermissionsBits.ATTACH_FILES, channel);
        if (target.kind === "file" ? !canUpload : !dm && !PermissionStore.can(PermissionsBits.SEND_MESSAGES, channel)) return;
        try {
            await sendFavorite(event.channelId, target, canUpload);
        } catch {
            showToast?.(`Couldn't upload ${target.filename}`, "critical");
        }
    }
}

async function sendFavorite(channelId: string, target: FavoriteEntry, canUpload: boolean): Promise<void> {
    const kind = entryKind(target);
    const url = URL.parse(target.url);
    const stickerId = target.stickerId ?? (kind === "sticker" ? url?.pathname.match(/^\/stickers\/(\d+)/)?.[1] : undefined);
    const runId = currentRunId;
    if (!stickerId) await refreshDiscordUrls([target.url]);
    if (!active || runId !== currentRunId || !favorites.includes(target)) return;
    if (kind === "file" || (settings.store.uploadMedia && kind === "gif" && canUpload && url && DISCORD_CDN_HOSTS.has(url.host))) {
        if (!url || url.protocol !== "https:" || !DISCORD_CDN_HOSTS.has(url.host)) return;
        const response = await fetch(target.url);
        if (!response.ok) throw new Error("Could not download favorite.");
        const bytes = await response.bytes();
        if (!active || runId !== currentRunId || !favorites.includes(target) || SelectedChannelStore.getChannelId() !== channelId) return;
        const ext = target.filename.lastIndexOf(".");
        const name = target.title == null ? target.filename : target.title + (ext > 0 ? target.filename.slice(ext) : "");
        const filename = name.replace(/[\\/"\r\n]/g, "_") || "file";
        const contentType = response.headers.get("content-type")?.split(";")[0] || target.contentType || "application/octet-stream";
        const attachments = [{ id: 0, filename, description: target.description }];
        await RestAPI.post({
            url: `/channels/${channelId}/messages`,
            body: { payload_json: JSON.stringify({ attachments }) },
            file: { field: "files[0]", filename, contentType, bytes },
        });
        return;
    }
    const res = await RestAPI.post({
        url: `/channels/${channelId}/messages`,
        body: stickerId ? { sticker_ids: [stickerId] } : { content: target.url },
    });
    if (!res.ok) throw new Error("Send failed");
}

definePlugin({
    name: "FavoriteAnything",
    description: "Favorite any image, video, or file attachment",
    tags: ["Chat", "Media", "Utility"],
    authors: [Devs.Davri, Devs.nin0dev],
    settings,

    async start() {
        active = true;
        const runId = ++currentRunId;
        const saved = await DataStore.get<unknown[]>(STORE_KEY);
        if (!active || runId !== currentRunId) return;
        if (Array.isArray(saved)) {
            favorites = saved
                .map((item): FavoriteEntry | null => {
                    if (typeof item === "string" && item) {
                        return { url: item, filename: filenameFromUrl(item) };
                    }
                    if (item && typeof item === "object" && typeof (item as any).url === "string") {
                        const obj = item as any;
                        return {
                            url: obj.url,
                            filename: typeof obj.filename === "string" && obj.filename ? obj.filename : filenameFromUrl(obj.url),
                            size: typeof obj.size === "number" ? obj.size : undefined,
                            contentType: typeof obj.contentType === "string" ? obj.contentType : undefined,
                            kind: obj.kind === "emoji" || obj.kind === "sticker" ? obj.kind : undefined,
                            preview: typeof obj.preview === "string" ? obj.preview : undefined,
                            stickerId: typeof obj.stickerId === "string" ? obj.stickerId : undefined,
                        };
                    }
                    return null;
                })
                .filter((x): x is FavoriteEntry => x !== null);
        }

        addMessageAccessory("FavoriteAnything", ({ message, messageId }) => {
            embedButtons.delete(messageId);
            const { attachments, embeds, components } = message.message_snapshots?.[0]?.message ?? message;
            if (!attachments?.length && !embeds?.length && !components?.length) return null;
            const items = extractEntries({ attachments, embeds, components }).filter(item => URL.parse(item.url)?.protocol === "https:");
            if (!items.length) return null;
            const buttons = new Map<string, FavoriteEntry>();
            const saved = new Set(favorites.map(entryKey));
            const children = items.map((item): Equicord.UiNode => {
                const action = `favorite-embed-${++buttonId}`;
                buttons.set(action, item);
                const selected = saved.has(entryKey(item));
                return {
                    type: "button",
                    id: action,
                    action,
                    icon: "icons/Star.svg",
                    label: items.length === 1 ? "" : item.filename.slice(0, 30),
                    tooltip: `${selected ? "Unfavorite" : "Favorite"} ${item.filename}`,
                    variant: selected ? "primary" : "secondary",
                    size: "small",
                };
            });
            embedButtons.set(messageId, buttons);
            if (embedButtons.size > 1000) embedButtons.delete(embedButtons.keys().next().value!);
            return { type: "row", gap: 4, wrap: true, children };
        }, undefined, event => {
            const item = embedButtons.get(event.messageId ?? "")?.get(event.action ?? "");
            if (item) toggleFavorites([item], event.messageId);
        });

        cleanups.push(
            addContextMenuItem("message", {
                icon: "icons/Star.svg",
                id: "vc-favorite-anything",
                label: "Favorite Attachment",
                render(context) {
                    if (context.emojiId || context.stickerId) return null;
                    const { attachmentId } = context;
                    const selected = attachmentId && !context.messageId ? imageTarget(context) : undefined;
                    if (selected && !selected.message) return null;
                    return {
                        async onClick(event) {
                            const runId = currentRunId;
                            const message = selected?.message ?? await getContextMessage(event);
                            if (active && currentRunId === runId) toggleFavorites(extractEntries(message, attachmentId), selected?.messageId ?? event.messageId);
                        },
                    };
                },
            }),
            addExpressionPickerButton(PICKER_ID, {
                label: "Favourite Anything",
                onAction: onPickerAction,
            }),
        );
        const synced = FrecencyStore.getCurrentValue();
        if (synced) readFavorites(synced);
        else publishFavorites();
    },

    gateway: {
        READY() {
            currentRunId++;
            favorites = favorites.filter(item => !item.syncedUrl);
            publishFavorites();
        },
        USER_SETTINGS_PROTO_UPDATE(data) {
            if ((data.settings ?? data).type !== 2) return;
            const synced = FrecencyStore.getCurrentValue();
            if (synced) readFavorites(synced);
        },
    },

    stop() {
        active = false;
        currentRunId++;
        removeMessageAccessory("FavoriteAnything");
        embedButtons.clear();
        while (cleanups.length) cleanups.pop()?.();
        favorites = [];
    },
});
