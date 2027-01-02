import { addMessageAccessory, refreshMessageAccessories, removeMessageAccessory } from "@api/MessageAccessories";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, migratePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, RelationshipStore, UserStore } from "@api/Stores";
import { Devs, EquicordDevs } from "@utils/constants";
import { memberEvents } from "@utils/memberEvents";
import { avatarUrlFor } from "@utils/mentionAccessory";
import { openModal } from "@utils/modal";
import { openChannel, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

import { timestampFromSnowflake } from "../shared/snowflake";

const CHANNEL_ICONS: Record<number, string> = {
    2: "VoiceNormal", 5: "Announcements", 10: "Thread", 11: "Thread", 12: "Thread",
    13: "Stage", 15: "Forum", 16: "ImageText",
};

const settings = definePluginSettings({
    resendOnFail: {
        description: "This will attempt to resend a forwarded message if the forward fails. Could cause unintentional pings or text spam. Bypasses NSFW restrictions.",
        type: OptionType.BOOLEAN,
        default: true,
        restartNeeded: true,
    },
    forwardPreface: {
        description: "What should the forwarded message be prefaced with",
        type: OptionType.SELECT,
        options: [
            { label: ">", value: ">", default: true },
            { label: "-#", value: "-#" },
        ],
        hidden: (): boolean => !settings.store.resendOnFail,
    },
    dontFollowForwards: {
        displayName: "Don't Follow Forwards",
        description: "After forwarding a single message, don't jump to it. Hold shift to ignore this behavior.",
        type: OptionType.BOOLEAN,
        default: false,
        restartNeeded: true,
    },
    selfForward: {
        description: "Show the current channel in the forward list popup.",
        type: OptionType.BOOLEAN,
        default: false,
        restartNeeded: true,
    },
});

interface CachedAttachment {
    id?: string;
    url: string;
}

interface CachedMessage {
    channelId: string;
    content: string;
    attachments: CachedAttachment[];
    messageReference?: Record<string, any>;
}

const cachedMessages = new Map<string, CachedMessage>();
const footers = new Map<string, Set<string>>();
let midnight: number | undefined;
let labelLocale = "";
let labels: Record<string, string> = {};

function refreshFooters({ id, channel_id }: { id?: string; channel_id?: string }) {
    id ??= channel_id;
    if (!id) return;
    for (const [messageId, ids] of footers) {
        if (ids.has(id)) refreshMessageAccessories(messageId);
    }
}

function refreshMatchingFooters(changed: Set<string>) {
    if (!changed.size) return;
    for (const [messageId, ids] of footers) {
        for (const id of ids) {
            if (!changed.has(id)) continue;
            refreshMessageAccessories(messageId);
            break;
        }
    }
}

const members = memberEvents((_, batch) => {
    if (!footers.size) return;
    const users = new Set<string>();
    for (const member of batch) {
        if (member?.user?.id) users.add(member.user.id);
    }
    refreshMatchingFooters(users);
});

function localDay(date: Date) {
    return Date.UTC(date.getFullYear(), date.getMonth(), date.getDate());
}

function extractAttachments(list: unknown): CachedAttachment[] {
    if (!Array.isArray(list)) return [];
    const out: CachedAttachment[] = [];
    for (const a of list) {
        if (typeof a?.url === "string" && a.url) {
            out.push({ id: a.id != null ? String(a.id) : undefined, url: a.url });
        }
    }
    return out;
}

function cacheMessage(msg: Record<string, any>): void {
    if (typeof msg?.id !== "string") return;
    if (cachedMessages.size >= 1000 && !cachedMessages.has(msg.id)) {
        const oldest = cachedMessages.keys().next().value;
        if (oldest !== undefined) cachedMessages.delete(oldest);
    }
    const contentMessage = msg.message_snapshots?.[0]?.message ?? msg;
    const attachments = extractAttachments(contentMessage.attachments);
    cachedMessages.set(msg.id, {
        channelId: typeof msg.channel_id === "string" ? msg.channel_id : "",
        content: typeof contentMessage.content === "string" ? contentMessage.content : "",
        attachments,
        messageReference: msg.message_reference && typeof msg.message_reference === "object"
            ? msg.message_reference
            : undefined,
    });
}

function resolveOriginalMessage(channelId: string | undefined, messageId: string): CachedMessage | null {
    const stored = channelId ? MessageStore.getMessage(channelId, messageId) : undefined;
    if (stored) {
        const contentMessage = stored.message_snapshots?.[0]?.message ?? stored;
        return {
            channelId: String(stored.channel_id ?? channelId ?? ""),
            content: typeof contentMessage.content === "string" ? contentMessage.content : "",
            attachments: extractAttachments(contentMessage.attachments),
            messageReference: stored.message_reference,
        };
    }
    return cachedMessages.get(messageId) ?? null;
}

migratePluginSettings("BetterForwards", "ForwardAnywhere");
definePlugin({
    name: "BetterForwards",
    description: "Message forward utilities including NSFW bypass and UI improvements.",
    authors: [Devs.thororen, Devs.sadan, Devs.nin0dev, EquicordDevs.VillainsRule, Devs.Davri],
    tags: ["Chat", "Utility"],
    searchTerms: ["selfForward", "betterForwardMeta"],
    settings,

    start() {
        addMessageAccessory("BetterForwards", ({ message, channel }) => {
            const ref = message.message_reference;
            if (ref?.type !== 1 || !ref.channel_id || !/^\d{1,20}$/.test(ref.message_id)) return null;

            const source = ChannelStore.getChannel(ref.channel_id);
            const guildId = ref.guild_id ?? source?.guild_id;
            footers.delete(message.id);
            if (footers.size >= 512) footers.delete(footers.keys().next().value!);
            const ids = new Set<string>([ref.channel_id, message.channel_id]);
            if (guildId) ids.add(guildId);
            footers.set(message.id, ids);
            const targetGuild = channel?.guild_id ?? message.guild_id;
            const guild = guildId && guildId !== targetGuild ? GuildStore.getGuild(guildId) : null;
            let name = guildId ? "unknown channel" : "Unknown User";
            let image: string | undefined;
            const icon = guildId ? CHANNEL_ICONS[source?.type ?? 0] ?? "Text" : "At";
            if (guildId && source?.name) {
                name = source.name;
            } else if (!guildId && (source?.type === 1 || source?.type === 3)) {
                const group = source.type === 3;
                const names: string[] = [];
                if (group && source.icon) image = `https://cdn.discordapp.com/channel-icons/${source.id}/${source.icon}.png?size=64`;
                const recipients = source.recipients?.length ? source.recipients : source.recipient_ids;
                for (const recipient of group && source.name ? [] : recipients ?? []) {
                    const id = typeof recipient === "string" ? recipient : recipient?.id;
                    if (!id) continue;
                    ids.add(id);
                    const user = UserStore.getUser(id) ?? (typeof recipient === "object" ? recipient : undefined);
                    if (!group && !user) continue;
                    const label = RelationshipStore.getRelationship(id)?.nickname || user?.global_name || user?.username;
                    if (label) names.push(label);
                    if (!group) {
                        image = avatarUrlFor(id, user).url;
                        break;
                    }
                }
                name = source.name || names.join(", ") || (group ? "Group DM" : "Direct message");
            }
            const sent = new Date(timestampFromSnowflake(ref.message_id));
            const now = new Date();
            const days = (localDay(now) - localDay(sent)) / 86_400_000;
            const locale = equicord.userSettings.getSetting<string>("localization", "locale") ?? "en-US";
            const hour = sent.getHours();
            const minute = String(sent.getMinutes()).padStart(2, "0");
            const time = locale === "en-US"
                ? `${hour % 12 || 12}:${minute} ${hour < 12 ? "AM" : "PM"}`
                : `${String(hour).padStart(2, "0")}:${minute}`;
            let timestamp: string;
            if (days === 0 || days === 1) {
                if (locale !== labelLocale) {
                    labelLocale = locale;
                    labels = locale.startsWith("en") ? {} : equicord.userSettings.nativeLabels({ nav: ["Today", "Yesterday"] });
                }
                const key = days === 0 ? "Today" : "Yesterday";
                timestamp = `${labels[key] ?? key}${locale.startsWith("en") ? " at " : " "}${time}`;
                midnight ??= setTimeout(() => {
                    midnight = undefined;
                    refreshMessageAccessories();
                }, new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1).getTime() - now.getTime());
            } else {
                const year = sent.getFullYear();
                const month = String(sent.getMonth() + 1).padStart(2, "0");
                const day = String(sent.getDate()).padStart(2, "0");
                const date = locale === "en-US" ? `${month}/${day}/${year}`
                    : /^(ja|zh|ko)/.test(locale) ? `${year}/${month}/${day}`
                        : /^(de|ru|pl|tr|uk)/.test(locale) ? `${day}.${month}.${year}` : `${day}/${month}/${year}`;
                timestamp = `${date} ${time}`;
            }
            const children: Equicord.UiNode[] = [];
            const element = { type: "row", align: "center", gap: 2, paddingLeft: 2, paddingY: 1, radius: 4 } as const;
            const link = { ...element, hoverColor: "theme:interactive-text-hover", hoverBackground: "theme:interactive-background-hover" };
            const label = { type: "text", size: 14, weight: 400, color: "theme:text-muted" } as const;
            const arrow: Equicord.UiNode = { type: "icon", icon: "icons/ChevronSmallRight.svg", size: 12, color: label.color };
            if (guildId && guildId !== targetGuild) {
                const icon = guild?.icon;
                const server: Equicord.UiNode[] = [];
                if (icon) {
                    const src = `https://cdn.discordapp.com/icons/${guildId}/${icon}.${icon.startsWith("a_") ? "gif" : "webp"}?size=64`;
                    server.push({ type: "image", src, size: 16, radius: 4 });
                } else if (typeof guild?.name === "string" && guild.name) {
                    const acronym = guild.name.replace(/'s /g, " ").replace(/\w+/g, word => word[0]).replace(/\s/g, "");
                    server.push({
                        type: "row", justify: "center", width: 16, height: 16, radius: 4, overflowHidden: true,
                        background: "theme:background-base-lower",
                        children: [{ type: "text", text: acronym, size: 9.6, color: "theme:text-default" }],
                    });
                }
                server.push({ ...label, text: guild?.name || "View server" }, arrow);
                children.push({ ...link, action: `server:${guildId}`, children: server });
            }
            const origin: Equicord.UiNode[] = [];
            if (image) origin.push({ type: "image", src: image, size: 16, radius: 8 });
            else if (!source || guildId) origin.push({ type: "icon", icon: `icons/${icon}.svg`, size: 16, color: label.color });
            origin.push({ ...label, text: name }, arrow);
            children.push({ ...link, action: `${guildId ?? ""}:${ref.channel_id}:${ref.message_id}`, children: origin });
            children.push({ ...element, children: [{ ...label, text: timestamp }] });
            return {
                type: "row",
                marginTop: 3,
                marginLeft: -2,
                gap: 0,
                align: "center",
                wrap: true,
                children,
            };
        }, undefined, async event => {
            if (event.action?.startsWith("server:")) {
                const id = event.action.slice(7);
                if (!/^\d{1,20}$/.test(id)) return;
                const guild = GuildStore.getGuild(id) ?? await RestAPI.get<Record<string, any>>({ url: `/guilds/${id}/preview` })
                    .then(response => response.body).catch(() => null);
                if (!guild?.name) {
                    showToast?.("Server preview unavailable.", "info");
                    return;
                }
                const children: Equicord.UiNode[] = [];
                if (guild.icon) children.push({ type: "image", src: `https://cdn.discordapp.com/icons/${id}/${guild.icon}.webp?size=128`, size: 64, radius: 16 });
                if (guild.description) children.push({ type: "text", text: guild.description });
                const members = guild.member_count ?? guild.approximate_member_count;
                if (members != null) children.push({ type: "text", text: `${members} members`, color: "muted" });
                children.push({ type: "text", text: `Server ID: ${id}`, color: "muted" });
                openModal({ title: guild.name, body: { type: "stack", gap: 6, children } });
                return;
            }
            const [guild, channel, message] = (event.action ?? "").split(":");
            if (channel && message) openChannel?.(channel, guild || null, message);
        });
    },

    stop() {
        removeMessageAccessory("BetterForwards");
        clearTimeout(midnight);
        midnight = undefined;
        cachedMessages.clear();
        footers.clear();
    },

    gateway: {
        READY() {
            cachedMessages.clear();
            footers.clear();
        },
        CHANNEL_CREATE: refreshFooters,
        CHANNEL_UPDATE: refreshFooters,
        CHANNEL_DELETE: refreshFooters,
        CHANNEL_RECIPIENT_ADD: refreshFooters,
        CHANNEL_RECIPIENT_REMOVE: refreshFooters,
        USER_UPDATE: refreshFooters,
        ...members,
        READY_SUPPLEMENTAL(data) {
            members.READY_SUPPLEMENTAL(data);
            if (!footers.size || !Array.isArray(data.lazy_private_channels)) return;
            const channels = new Set<string>();
            for (const channel of data.lazy_private_channels) {
                if (channel?.id) channels.add(channel.id);
            }
            refreshMatchingFooters(channels);
        },
        THREAD_CREATE: refreshFooters,
        THREAD_UPDATE: refreshFooters,
        THREAD_DELETE: refreshFooters,
        THREAD_LIST_SYNC({ guild_id }) {
            refreshFooters({ id: guild_id });
        },
        GUILD_CREATE: refreshFooters,
        GUILD_UPDATE: refreshFooters,
        GUILD_DELETE: refreshFooters,
        RELATIONSHIP_ADD: refreshFooters,
        RELATIONSHIP_UPDATE: refreshFooters,
        RELATIONSHIP_REMOVE: refreshFooters,
        MESSAGE_DELETE({ id }) {
            cachedMessages.delete(id);
        },
        MESSAGE_DELETE_BULK({ ids }) {
            if (Array.isArray(ids)) for (const id of ids) cachedMessages.delete(id);
        },
        MESSAGE_CREATE(msg: Record<string, any>) {
            cacheMessage(msg);
            if (msg.author) refreshFooters(msg.author);
        },
        MESSAGE_UPDATE(msg: Record<string, any>) {
            cacheMessage(msg);
            if (msg.author) refreshFooters(msg.author);
        },
    },

    onBeforeRestRequest(req) {
        if (!settings.store.resendOnFail) return;
        if (req.method !== "POST" || !req.body || typeof req.body !== "object") return;
        const urlMatch = req.url.match(/^\/channels\/(\d+)\/messages(?:\?|$)/);
        if (!urlMatch) return;
        const destChannelId = urlMatch[1];

        const ref = req.body.message_reference;
        if (!ref || ref.type !== 1 || typeof ref.message_id !== "string") return;

        const sourceChannelId = typeof ref.channel_id === "string" ? ref.channel_id : undefined;
        const sourceChannel = sourceChannelId ? ChannelStore.getChannel(sourceChannelId) : undefined;
        const destChannel = ChannelStore.getChannel(destChannelId);
        if (!sourceChannel?.nsfw || destChannel?.nsfw) return;

        const orig = resolveOriginalMessage(sourceChannelId, ref.message_id);
        if (!orig) return;

        const preface = settings.store.forwardPreface === "-#" ? "-#" : ">";
        const newLine = `\n${preface} `;
        const trimmedContent = orig.content.trim();
        const originRef = sourceChannelId || orig.channelId || destChannelId;
        const prefix = `${newLine}*Forwarded from <#${originRef}>*${newLine}${trimmedContent.replaceAll("\n", newLine)}`;
        const additionalMessage = typeof req.body.content === "string" ? req.body.content.trim() : "";
        const suffix = additionalMessage ? `\n${additionalMessage}` : "";

        const onlyAttachmentIdsRaw = req.body.forward_only?.only_attachment_ids ?? ref.forward_only?.only_attachment_ids;
        const onlyAttachmentIds = Array.isArray(onlyAttachmentIdsRaw)
            ? new Set(onlyAttachmentIdsRaw.map(String))
            : null;
        const selectedAttachments = (onlyAttachmentIds
            ? orig.attachments.filter(a => a.id !== undefined && onlyAttachmentIds.has(a.id))
            : orig.attachments
        ).map(a => a.url);

        if (!trimmedContent && selectedAttachments.length === 0 && !additionalMessage) return;

        delete req.body.message_reference;
        delete req.body.forward_only;
        if (selectedAttachments.length > 0) {
            const chunkSize = 5;
            const firstGroup = selectedAttachments.slice(0, chunkSize);
            let firstText = `${prefix}${newLine}Attachments:${newLine}${firstGroup.join(newLine)}`;
            if (selectedAttachments.length <= chunkSize) firstText += suffix;
            req.body.content = firstText;

            for (let i = chunkSize; i < selectedAttachments.length; i += chunkSize) {
                const group = selectedAttachments.slice(i, i + chunkSize);
                let chunkText = `${newLine}${group.join(newLine)}`;
                if (i + chunkSize >= selectedAttachments.length) chunkText += suffix;
                void RestAPI.post({
                    url: `/channels/${destChannelId}/messages`,
                    body: { content: chunkText },
                }).catch(() => { });
            }
        } else {
            req.body.content = prefix + suffix;
        }
    },
});
