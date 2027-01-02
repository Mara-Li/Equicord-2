import { addMessageAccessory, refreshMessageAccessories, removeMessageAccessory } from "@api/MessageAccessories";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { componentPreview, messageMarkdown } from "@utils/inlineMarkdown";
import { avatarUrlFor } from "@utils/mentionAccessory";
import { linkedChannel, linkedChannelEvents, messageLinks } from "@utils/messageLinks";
import { openChannel } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const TENOR_RE = /^https:\/\/(?:www\.)?tenor\.com\//;
const DISCORD_IMAGE = /^https:\/\/(?:media\.discordapp\.net\/|cdn\.discordapp\.com\/attachments\/)/;
const MAX_CACHE = 300;

interface CachedLinkedMsg {
    sources: Set<string>;
    authorName: string;
    authorAvatar?: string;
    content: string;
    components?: (string | Equicord.UiNode)[];
    files: string[];
    stickers: Equicord.UiNode[];
    mentions: Record<string, any>[];
    timestamp?: string;
    images: Map<string, { width: number; height: number }>;
    guildId: string;
    channelId: string;
    parentId?: string;
    recipientId?: string;
    messageId: string;
    authorId?: string;
    attachmentsCount: number;
    embedsCount: number;
    embedText: {
        author: string;
        title: string;
        description: string;
        fields: { name: string; value: string; inline: boolean }[];
        pictures: Equicord.UiNode[];
        footer: string;
    }[];
    requiresRich: boolean;
}

const messageCache = new Map<string, CachedLinkedMsg>();
const inFlight = new Map<string, Promise<CachedLinkedMsg | undefined>>();
let fetchQueue = Promise.resolve();

function clearCache() {
    inFlight.clear();
    messageCache.clear();
    fetchQueue = Promise.resolve();
}

function parseIdList(): Set<string> {
    const out = new Set<string>();
    for (const part of settings.store.idList.split(/[,\n]/)) {
        const s = part.trim();
        if (s) out.add(s);
    }
    return out;
}

function isAllowed(guildId: string, channelId: string, linkingAuthorId?: string): boolean {
    const ids = parseIdList();
    const matched = ids.has(guildId) || ids.has(channelId) || (linkingAuthorId ? ids.has(linkingAuthorId) : false);
    return settings.store.listMode === "whitelist" ? matched : !matched;
}

function noContent(attachments: number, embeds: number): string {
    if (!attachments && !embeds) return "(no text content)";
    if (!attachments) return `[no content, ${embeds} embed${embeds !== 1 ? "s" : ""}]`;
    if (!embeds) return `[no content, ${attachments} attachment${attachments !== 1 ? "s" : ""}]`;
    return `[no content, ${attachments} attachment${attachments !== 1 ? "s" : ""} and ${embeds} embed${embeds !== 1 ? "s" : ""}]`;
}

function previewText(value: unknown) {
    return typeof value === "string" ? value.replace(/\|\|[\s\S]*?(?:\|\||$)/g, "[spoiler]") : "";
}

function imageSource(image: Record<string, any>, seen: Set<string>) {
    if (!image || image.spoiler || seen.size >= 10) return;
    const src = image.proxy_url ?? image.proxyURL ?? image.url;
    if (typeof src !== "string" || !DISCORD_IMAGE.test(src)) return;
    if (src.includes("/SPOILER_") || seen.has(src)) return;
    seen.add(src);
    return src;
}

function previewImage(src: string, width: number, height: number, compact: boolean) {
    const image: Equicord.UiNode = { type: "image", src, width: compact ? 180 : 300, animated: /\.gif(?:[?#]|$)/i.test(src) };
    if (Number.isSafeInteger(width) && width > 0 && Number.isSafeInteger(height) && height > 0) {
        const limit = compact && width > height ? 400 : 300;
        const scale = Math.min(1, limit / Math.max(width, height));
        image.width = Math.max(1, Math.round(width * scale));
        image.height = Math.max(1, Math.round(height * scale));
    }
    return image;
}

function toCachedMessage(msg: Record<string, any>, fallbackGuildId: string, fallbackChannelId: string): CachedLinkedMsg {
    const author = msg.author ?? {};
    const attachments: Record<string, any>[] = Array.isArray(msg.attachments) ? msg.attachments : [];
    const embeds: Record<string, any>[] = Array.isArray(msg.embeds) ? msg.embeds : [];
    const preview = componentPreview(msg);
    let components: CachedLinkedMsg["components"];
    const seen = new Set<string>();
    const files: string[] = [];
    const media: Record<string, any>[] = [];
    if (preview) {
        components = [];
        for (const part of preview.parts) {
            if (typeof part === "string") {
                components.push(previewText(part));
            } else if (!part.media) {
                components.push({ type: "text", text: part.file.filename, size: 14 });
            } else if (part.file.content_type?.startsWith?.("image/")) {
                const src = imageSource(part.file, seen);
                if (src) components.push(previewImage(src, part.file.width, part.file.height, false));
            }
        }
    } else {
        for (const file of attachments) {
            if (!file || file.spoiler || file.filename?.startsWith?.("SPOILER_")) continue;
            const image = file.content_type ? file.content_type.startsWith?.("image/") : /\.(png|jpe?g|gif|webp)$/i.test(file.filename ?? "");
            if (image) media.push(file);
            else if (typeof file.filename === "string" && file.filename && files.length < 10) files.push(file.filename);
        }
    }
    const stickers: Equicord.UiNode[] = [];
    if (!components && Array.isArray(msg.sticker_items)) {
        for (const sticker of msg.sticker_items.slice(0, 3)) {
            if (!/^\d{1,20}$/.test(sticker?.id)) continue;
            const name = typeof sticker.name === "string" && sticker.name || "Sticker";
            const format = sticker.format_type;
            if (format !== 1 && format !== 2 && format !== 4) {
                stickers.push({ type: "text", text: name });
                continue;
            }
            stickers.push({
                type: "image", size: 160, radius: 0, tooltip: name, animated: format !== 1,
                src: `https://media.discordapp.net/stickers/${sticker.id}.${format === 4 ? "gif" : "png"}?size=160`,
            });
        }
    }
    const embedText: CachedLinkedMsg["embedText"] = [];
    for (const embed of embeds) {
        if (!embed || embed.spoiler) continue;
        if (embedText.length < 10) {
            const author = previewText(embed.author?.name);
            const title = previewText(embed.title);
            const description = previewText(embed.description);
            const footer = previewText(embed.footer?.text);
            const fields = [];
            if (Array.isArray(embed.fields)) {
                for (const field of embed.fields.slice(0, 25)) {
                    const name = previewText(field?.name);
                    const value = previewText(field?.value);
                    if (name && value) fields.push({ name, value, inline: field.inline === true });
                }
            }
            const pictures: Equicord.UiNode[] = [];
            if (embed.type === "rich") {
                for (const image of [embed.thumbnail, embed.image]) {
                    const src = imageSource(image, seen);
                    if (src) pictures.push(previewImage(src, image.width, image.height, false));
                }
            }
            if (author || title || description || fields.length || pictures.length || footer) {
                embedText.push({ author, title, description, fields, pictures, footer });
            }
        }
        if (embed?.type === "image" || (embed?.type === "gifv" && !TENOR_RE.test(embed.url ?? ""))) {
            const image = embed.image ?? embed.thumbnail;
            if (image?.spoiler || embed.url?.includes?.("/SPOILER_")) continue;
            if (embed.type === "gifv" && typeof embed.url === "string" && DISCORD_IMAGE.test(embed.url) && /\.gif(?:[?#]|$)/i.test(embed.url)) {
                media.push({ url: embed.url, width: image?.width, height: image?.height });
            } else if (image) media.push(image);
        }
    }
    const images = new Map<string, { width: number; height: number }>();
    for (const image of media) {
        if (seen.size >= 10) break;
        const src = imageSource(image, seen);
        if (src) images.set(src, { width: image.width, height: image.height });
    }

    const requiresRich = !!components || (Array.isArray(msg.components) && msg.components.length > 0)
        || attachments.some(a => !a?.content_type?.startsWith?.("image/"))
        || embeds.some(e => e?.type !== "image" && (e?.type !== "gifv" || TENOR_RE.test(String(e?.url ?? ""))));

    return {
        sources: new Set(),
        authorName: author.global_name || author.username || "Unknown User",
        authorAvatar: author.id && author.avatar
            ? `https://cdn.discordapp.com/avatars/${author.id}/${author.avatar}.${String(author.avatar).startsWith("a_") ? "gif" : "png"}`
            : undefined,
        content: previewText(msg.content),
        components,
        stickers,
        files,
        embedText,
        mentions: Array.isArray(msg.mentions) ? msg.mentions : [],
        timestamp: typeof msg.timestamp === "string" ? msg.timestamp : undefined,
        images,
        guildId: typeof msg.guild_id === "string" ? msg.guild_id : fallbackGuildId,
        channelId: typeof msg.channel_id === "string" ? msg.channel_id : fallbackChannelId,
        messageId: String(msg.id),
        authorId: typeof author.id === "string" ? author.id : undefined,
        attachmentsCount: attachments.length,
        embedsCount: embeds.length,
        requiresRich,
    };
}

function storeCachedMessage(entry: CachedLinkedMsg): void {
    const key = `${entry.channelId}:${entry.messageId}`;
    if (!messageCache.has(key) && messageCache.size >= MAX_CACHE) {
        const oldest = messageCache.keys().next().value;
        if (oldest !== undefined) messageCache.delete(oldest);
    }
    messageCache.set(key, entry);
}

function channelLocation(guildId: string, channelId: string) {
    const ch = ChannelStore.getChannel(channelId);
    if (ch?.type === 1) {
        const recipient = ch.recipient_ids?.[0] ?? ch.recipients?.[0];
        const id = typeof recipient === "string" ? recipient : recipient?.id;
        const user = id && UserStore.getUser(id);
        const member = ch.recipients?.[0];
        const display = user?.global_name === undefined ? member?.global_name : user.global_name;
        const name = display || user?.username || member?.username;
        return {
            recipientId: id,
            label: name ? `Direct Message - @${name}` : "Direct Message",
            src: id && (user || member) ? avatarUrlFor(id, { ...member, ...user }).url : undefined,
        };
    }
    if (ch?.type === 3) return {
        label: ch.name ? `Group DM - ${ch.name}` : "Group DM",
        src: ch.icon ? `https://cdn.discordapp.com/channel-icons/${channelId}/${ch.icon}.png?size=64` : undefined,
    };
    const resolvedGuildId = ch?.guild_id ?? (guildId !== "@me" ? guildId : undefined);
    const guild = resolvedGuildId ? GuildStore.getGuild(resolvedGuildId) : undefined;
    const label = ch?.name ? `${guild?.name || "Server"} - #${ch.name}`
        : guildId === "@me" ? "Direct Message" : `Jump to message #${channelId}`;
    const src = guild?.icon
        ? `https://cdn.discordapp.com/icons/${resolvedGuildId}/${guild.icon}.${guild.icon.startsWith("a_") ? "gif" : "webp"}?size=64`
        : undefined;
    return { label, src };
}

function resolveLink(channelId: string, messageId: string, authorId: string) {
    const channel = linkedChannel(channelId);
    if (!channel || !isAllowed(channel.guild_id ?? "@me", channelId, authorId)) return;
    const key = channelId + ":" + messageId;
    const cached = messageCache.get(key);
    if (cached) return cached;
    const stored = MessageStore.getMessage(channelId, messageId);
    if (stored) {
        if (stored.deleted) return;
        const entry = toCachedMessage(stored, channel.guild_id ?? "@me", channelId);
        storeCachedMessage(entry);
        return entry;
    }
    const pending = inFlight.get(key);
    if (pending) return pending;
    const request: Promise<CachedLinkedMsg | undefined> = fetchQueue.then(async () => {
        for (let attempt = 0; attempt < 3; attempt++) {
            if (inFlight.get(key) !== request || !linkedChannel(channelId) || !isAllowed(channel.guild_id ?? "@me", channelId, authorId)) return;
            try {
                const { body } = await RestAPI.get<any[]>({
                    url: `/channels/${channelId}/messages`,
                    query: { limit: 1, around: messageId },
                });
                if (inFlight.get(key) !== request || !Array.isArray(body)) return;
                const found = body.find(m => m?.id === messageId && m.channel_id === channelId);
                if (!found || found.deleted || !linkedChannel(channelId)) return;
                const entry = toCachedMessage(found, channel.guild_id ?? "@me", channelId);
                storeCachedMessage(entry);
                return entry;
            } catch (error) {
                const status = (error as { status?: number })?.status;
                if (status && status < 500) return;
            }
        }
    }).finally(() => {
        if (inFlight.get(key) === request) inFlight.delete(key);
    });
    fetchQueue = request.then(() => {}, () => {});
    inFlight.set(key, request);
    return request;
}

function isCompact(entry: CachedLinkedMsg) {
    const mode = settings.store.automodEmbeds;
    return mode === "always" || (mode === "prefer" && !entry.requiresRich);
}

function renderLinks(content: string, authorId: string, ancestors: string[], path: string): Equicord.UiNode[] {
    const nodes: Equicord.UiNode[] = [];
    for (const [id, channel] of messageLinks(content, ancestors)) {
        const key = channel + ":" + id;
        const entry = path ? resolveLink(channel, id, authorId) : messageCache.get(key);
        if (!entry) continue;
        if (entry instanceof Promise) {
            void entry.then(result => {
                if (result) refreshMessageAccessories(ancestors[0]);
            });
            continue;
        }
        const source = linkedChannel(channel);
        if (!source || !isAllowed(entry.guildId, channel, authorId)) continue;
        entry.parentId = source.parent_id;
        if (entry.sources.size >= MAX_CACHE) entry.sources.delete(entry.sources.values().next().value!);
        entry.sources.add(ancestors[0]);
        const compact = isCompact(entry);
        const author: Equicord.UiNode[] = [];
        if (!compact) author.push({ type: "avatar", userId: entry.authorId, name: entry.authorName, src: entry.authorAvatar, size: 24 });
        author.push({ type: "text", text: entry.authorName, weight: 600, size: 14 });
        const sent = new Date(entry.timestamp ?? NaN);
        if (!Number.isNaN(sent.getTime())) author.push({ type: "text", text: sent.toLocaleString(), color: "muted", size: 12 });
        const imageOnly = !entry.requiresRich && entry.images.size && entry.attachmentsCount <= entry.images.size;
        const components = compact ? undefined : entry.components;
        const hasBody = imageOnly || (!compact && (components?.length || entry.files.length || entry.images.size || entry.embedText.length || entry.stickers.length));
        const text = entry.content || (hasBody ? "" : noContent(entry.attachmentsCount, entry.embedsCount));
        const size = compact ? 13 : 14;
        const guildId = entry.guildId === "@me" ? undefined : entry.guildId;
        const children: Equicord.UiNode[] = [
            { type: "row", gap: 6, children: author },
        ];
        if (text) children.push(messageMarkdown(text, guildId, entry.mentions, size));
        if (!compact) {
            for (const part of components ?? []) {
                children.push(typeof part === "string" ? messageMarkdown(part, guildId, entry.mentions, size) : part);
            }
            for (const text of entry.files) children.push({ type: "text", text, size });
            children.push(...entry.stickers);
            for (const { author, title, description, fields, pictures, footer } of entry.embedText) {
                const body: Equicord.UiNode[] = [];
                if (author) body.push({ type: "text", text: author, weight: 600, size: 12 });
                if (title) body.push({ type: "text", text: title, weight: 600, size });
                if (description) body.push(messageMarkdown(description, guildId, entry.mentions, size));
                let row: Equicord.UiNode[] = [];
                for (const { name, value, inline } of fields) {
                    const label: Equicord.UiNode = { type: "text", text: name, weight: 600, size };
                    const content = messageMarkdown(value, guildId, entry.mentions, size);
                    if (!inline) {
                        body.push(label, content);
                        row = [];
                        continue;
                    }
                    if (!row.length) body.push({ type: "row", gap: 12, wrap: true, align: "start", children: row });
                    row.push({ type: "stack", gap: 4, flexGrow: 1, children: [label, content] });
                    if (row.length === 3) row = [];
                }
                body.push(...pictures);
                if (footer) body.push({ type: "text", text: footer, size: 12, color: "muted" });
                children.push({ type: "card", gap: 4, children: body });
            }
        }
        for (const [src, { width, height }] of entry.images) {
            if (compact && entry.components) break;
            children.push(previewImage(src, width, height, compact));
        }
        const action = path + key;
        if (!compact && ancestors.length < 3 && entry.authorId) {
            children.push(...renderLinks(entry.content, entry.authorId, [...ancestors, id], action + "/"));
        }
        const { label, src, recipientId } = channelLocation(entry.guildId, entry.channelId);
        entry.recipientId = recipientId;
        children.push({
            type: "row", gap: 4, action: openChannel ? action : undefined,
            children: [
                src ? { type: "image", src, size: 16, radius: 8 } : { type: "icon", icon: "icons/Link.svg", size: 13 },
                { type: "text", text: label, color: "link", size: 12 },
            ],
        });
        nodes.push(compact || !settings.store.messageBackgroundColor
            ? { type: "stack", gap: compact ? 2 : 5, children }
            : { type: "card", gap: 5, children });
    }
    return nodes;
}

function invalidate(channelId: string, id: string) {
    const key = channelId + ":" + id;
    inFlight.delete(key);
    const entry = messageCache.get(key);
    if (!entry) return;
    messageCache.delete(key);
    for (const source of entry.sources) refreshMessageAccessories(source);
}

const settings = definePluginSettings({
    messageBackgroundColor: {
        onChange: () => refreshMessageAccessories(),
        description: "Background color for messages in rich embeds",
        type: OptionType.BOOLEAN,
        default: false,
    },
    automodEmbeds: {
        onChange: () => refreshMessageAccessories(),
        description: "Use automod embeds instead of rich embeds (smaller but less info)",
        type: OptionType.SELECT,
        default: "never",
        options: [
            { label: "Always use automod embeds", value: "always" },
            { label: "Prefer automod embeds, but use rich embeds if some content can't be shown", value: "prefer" },
            { label: "Never use automod embeds", value: "never", default: true },
        ],
    },
    listMode: {
        onChange: () => refreshMessageAccessories(),
        description: "Whether to use ID list as blacklist or whitelist",
        type: OptionType.SELECT,
        default: "blacklist",
        options: [
            { label: "Blacklist", value: "blacklist", default: true },
            { label: "Whitelist", value: "whitelist" },
        ],
    },
    idList: {
        onChange: () => refreshMessageAccessories(),
        displayName: "ID List",
        description: "Guild/channel/user IDs to blacklist or whitelist (separate with comma)",
        type: OptionType.STRING,
        default: "",
        multiline: true,
    },
    clearMessageCache: {
        type: OptionType.COMPONENT,
        description: "Clear the linked message cache",
        render: (): Equicord.UiNode => ({
            type: "row",
            gap: 8,
            children: [
                {
                    type: "button",
                    id: "mle-clear",
                    label: `Clear the linked message cache (${messageCache.size})`,
                    icon: "icons/Trash.svg",
                    variant: "secondary",
                    size: "small",
                    action: "clear",
                },
            ],
        }),
        onAction: action => {
            if (action === "clear") {
                clearCache();
                refreshMessageAccessories();
            }
        },
    },
});

definePlugin({
    name: "MessageLinkEmbeds",
    description: "Adds a preview to messages that link another message",
    authors: [Devs.TheSun, Devs.Ven, Devs.RyanCaoDev],
    isVencord: true,
    tags: ["Chat", "Appearance"],
    settings,

    start() {
        addMessageAccessory("MessageLinkEmbeds", async ({ message, messageId, channelId }) => {
            if (typeof message.content !== "string" || !message.author) return null;
            const links = messageLinks(message.content, [messageId]);
            if (!links.size) return null;
            await Promise.all(Array.from(links, ([id, channel]) => resolveLink(channel, id, message.author.id)));
            const source = MessageStore.getMessage(channelId, messageId);
            if (!source?.author || source.content !== message.content || source.deleted) return null;
            return renderLinks(source.content, source.author.id, [messageId], "");
        }, 4, ({ action, channelId, messageId }) => {
            if (!action || !channelId || !messageId) return;
            const source = MessageStore.getMessage(channelId, messageId);
            if (!source?.author || source.deleted) return;
            const ancestors = [messageId];
            let target: CachedLinkedMsg | undefined;
            for (const key of action.split("/")) {
                if (ancestors.length > 3 || (target && isCompact(target))) return;
                const content = target?.content ?? source.content ?? "";
                const authorId = target ? target.authorId : source.author.id;
                target = messageCache.get(key);
                if (!target || !authorId || !linkedChannel(target.channelId) || !isAllowed(target.guildId, target.channelId, authorId)) return;
                if (messageLinks(content, ancestors).get(target.messageId) !== target.channelId) return;
                ancestors.push(target.messageId);
            }
            if (!target) return;
            openChannel?.(target.channelId, target.guildId === "@me" ? null : target.guildId, target.messageId);
        });
    },

    stop() {
        removeMessageAccessory("MessageLinkEmbeds");
        clearCache();
    },

    gateway: {
        ...linkedChannelEvents(messageCache),
        READY: clearCache,
        MESSAGE_UPDATE(data) {
            invalidate(data.channel_id, data.id);
        },
        MESSAGE_DELETE(data) {
            invalidate(data.channel_id, data.id);
        },
        MESSAGE_DELETE_BULK(data) {
            if (Array.isArray(data.ids)) for (const id of data.ids) invalidate(data.channel_id, id);
        },
    },
});
