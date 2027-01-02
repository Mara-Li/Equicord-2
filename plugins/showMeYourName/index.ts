import { findGroupChildrenByChildId } from "@api/ContextMenu";
import * as DataStore from "@api/DataStore";
import { updateMessage } from "@api/MessageUpdater";
import { definePluginSettings, migratePluginSetting } from "@api/Settings";
import { MessageStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { Devs, EquicordDevs } from "@utils/constants";
import { openModal } from "@utils/modal";
import { CUSTOM_NICKNAMES_KEY, isValidTemplate, resolveAuthorNameParts } from "@utils/nameFormat";
import definePlugin, { OptionType } from "@utils/types";

const ROLE_COLOR_PATTERN = /^role((?:\+|-)\d{0,4})?$/iu;
let running = false;
let customNicknames: Record<string, string> = {};

function isValidColor(color: string): boolean {
    const trimmed = color.trim();
    if (!color) return true;
    if (trimmed.length !== color.length) return false;
    if (trimmed.toLowerCase() === "role") return true;
    if (color.toLowerCase().includes("role")) {
        const m = ROLE_COLOR_PATTERN.exec(color);
        const pct = parseInt(m?.[1] || "", 10);
        return !isNaN(pct) && pct <= 100 && pct >= -100;
    }
    return /^(#[0-9a-f]{3,8}|(?:rgb|hsl)a?\([^)]+\)|var\(--[^)]+\)|[a-z]{3,20})$/i.test(trimmed);
}

const settings = definePluginSettings({
    messages: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display custom name format in messages.",
    },
    replies: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display custom name format in replies.",
    },
    mentions: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display custom name format in mentions.",
    },
    typingIndicator: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display the first available name listed in your custom name format in the typing indicator.",
    },
    memberList: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display the first available name listed in your custom name format in the members list, DMs list, friends list, and Active Now.",
    },
    searchAutocomplete: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display the first available name listed in your custom name format in mention and search autocomplete.",
    },
    profilePopout: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display the first available name listed in your custom name format in profile popouts.",
    },
    voiceChannels: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display the first available name listed in your custom name format in voice channels.",
    },
    reactions: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Display the first available name listed in your custom name format in reaction tooltips, and the full name in reaction popouts.",
    },
    styleDirectMessagesList: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show display name effects on unselected entries without requiring hover. Selected and hovered entries are still styled when disabled.",
    },
    styleDirectMessagesMessages: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show display name effects on message authors without requiring hover. Hovered names are still styled when disabled.",
    },
    styleFriendsList: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show display name effects without requiring hover. Hovered entries are still styled when disabled.",
    },
    styleActiveNow: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Show display name effects without requiring hover. Hovered entries are still styled when disabled.",
    },
    discriminators: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Append discriminators to usernames for bots. Discriminators were deprecated for users, but are still used for bots. By default, a bot's username is equivalent to a user's global name, therefore multiple bots can have the same username. Appending discriminators makes them unique again.",
    },
    hideDefaultAtSign: {
        type: OptionType.BOOLEAN,
        default: false,
        description: 'Hide the default "@" symbol before the name in mentions and replies. Only applied if either feature is enabled.',
    },
    truncateAllNamesWithStreamerMode: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Truncate all names, not just usernames, while in Streamer Mode.",
    },
    removeDuplicates: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "If any of the names are equivalent, remove them, leaving only the unique names.",
    },
    ignoreFonts: {
        type: OptionType.BOOLEAN,
        default: false,
        description: "For the non-primary names, use Discord's default fonts regardless of the user's custom nitro font.",
    },
    ignoreEffects: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "For non-primary names, use only the primary role color and omit display name effects.",
    },
    animateEffects: {
        type: OptionType.BOOLEAN,
        default: false,
        description: 'Animate role gradients and display name effects on non-primary names. This is disabled by "Ignore Effects" and reduced motion.',
    },
    alwaysAnimateEffects: {
        type: OptionType.BOOLEAN,
        default: false,
        displayName: "Always Animate Effects",
        description: "Force display name effects to animate when they would already be visible, even without hover.",
    },
    gradientGlow: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Add a glow to animated user gradients the same way server role gradients glow.",
    },
    nameSeparator: {
        type: OptionType.STRING,
        description: "The separator to use between names. The default is a single space.",
        default: " ",
    },
    friendNameOnlyInDirectMessages: {
        type: OptionType.BOOLEAN,
        default: false,
        description: "Only display friend names when in DMs, and not in servers.",
    },
    customNameOnlyInDirectMessages: {
        type: OptionType.BOOLEAN,
        default: false,
        description: "Only display custom names when in DMs, and not in servers.",
    },
    includedNames: {
        type: OptionType.STRING,
        description: "The order to display usernames, display names, nicknames, friend names, and custom names. Use the following placeholders: {user}, {display}, {nick}, {friend}, {custom}. You can provide multiple name options to use as fallbacks if one is unavailable by separating them with commas as such: {custom, friend, nick}. You can have up to three prefixes and three suffixes per name.",
        default: "{custom, friend, nick} [{display}] (@{user})",
        isValid: isValidTemplate,
    },
    customNameColor: {
        type: OptionType.STRING,
        description: 'The color to use for the custom name you assigned a user if it\'s not the first displayed. Accepts any valid CSS input. Use "Role" to follow the user\'s top role colors, nitro effect colors, or IRCColors color if enabled. Use "Role+-#" to adjust the brightness by that percentage (ex: "Role+15")',
        default: "Role-25",
        isValid: isValidColor,
    },
    friendNameColor: {
        type: OptionType.STRING,
        description: 'The color to use for a friend\'s nickname if it\'s not the first displayed. Accepts any valid CSS input. Use "Role" to follow the user\'s top role colors, nitro effect colors, or IRCColors color if enabled. Use "Role+-#" to adjust the brightness by that percentage (ex: "Role+15")',
        default: "Role-25",
        isValid: isValidColor,
    },
    nicknameColor: {
        type: OptionType.STRING,
        description: 'The color to use for the nickname if it\'s not the first displayed. Accepts any valid CSS input. Use "Role" to follow the user\'s top role colors, nitro effect colors, or IRCColors color if enabled. Use "Role+-#" to adjust the brightness by that percentage (ex: "Role+15")',
        default: "Role-25",
        isValid: isValidColor,
    },
    displayNameColor: {
        type: OptionType.STRING,
        description: 'The color to use for the display name if it\'s not the first displayed. Accepts any valid CSS input. Use "Role" to follow the user\'s top role colors, nitro effect colors, or IRCColors color if enabled. Use "Role+-#" to adjust the brightness by that percentage (ex: "Role+15")',
        default: "Role-25",
        isValid: isValidColor,
    },
    usernameColor: {
        type: OptionType.STRING,
        description: 'The color to use for the username if it\'s not the first displayed. Accepts any valid CSS input. Use "Role" to follow the user\'s top role colors, nitro effect colors, or IRCColors color if enabled. Use "Role+-#" to adjust the brightness by that percentage (ex: "Role+15")',
        default: "Role-25",
        isValid: isValidColor,
    },
    triggerNameRerender: {
        type: OptionType.BOOLEAN,
        description: "Trigger a name rerender by toggling this setting.",
        default: false,
        hidden: true,
    },
});

function formatAuthorName(author: Record<string, any>, nick: string | null, inGuild: boolean, isWebhook = false): string | null {
    const remaining = resolveAuthorNameParts(settings.store, customNicknames, author, nick, inGuild, isWebhook);
    if (!remaining) return null;
    const sep = settings.store.nameSeparator ?? " ";
    const [first, ...rest] = remaining;
    return [first.name, ...rest.map(p => `${p.prefix}${p.name}${p.suffix}`)].join(sep);
}

function formatPrimaryName(author: Record<string, any>, nick: string | null, inGuild: boolean): string | null {
    const remaining = resolveAuthorNameParts(settings.store, customNicknames, author, nick, inGuild);
    return remaining?.[0]?.name ?? null;
}

function rewriteMemberPrimaryName(member: Record<string, any> | undefined, inGuild: boolean): boolean {
    if (!member || typeof member !== "object") return false;
    const user = member.user && typeof member.user === "object"
        ? member.user
        : (member.user_id ? UserStore.getUser(String(member.user_id)) : undefined);
    if (!user) return false;
    const nick = typeof member.nick === "string" ? member.nick : null;
    const primary = formatPrimaryName(user, nick, inGuild);
    if (primary && member.nick !== primary) {
        member.nick = primary;
        return true;
    }
    return false;
}

function rewritePassiveNames(data: Record<string, any>, members: unknown, voices: unknown) {
    let changed = false;
    if (settings.store.memberList && Array.isArray(members)) {
        for (const member of members) if (rewriteMemberPrimaryName(member, true)) changed = true;
    }
    if (settings.store.voiceChannels && Array.isArray(voices)) {
        for (const voice of voices) if (rewriteMemberPrimaryName(voice?.member, true)) changed = true;
    }
    if (changed) return data;
}

const renderedNames = new Map<string, { original: string | null; displayed: string; }>();

function rewriteName(key: string, author: Record<string, any>, member: Record<string, any> | undefined, inGuild: boolean, webhook: boolean) {
    if (!author?.username) return false;
    const target = member ?? author;
    const field = member ? "nick" : "global_name";
    const cached = renderedNames.get(key);
    const current = target[field] ?? null;
    const original = cached && cached.displayed === current ? cached.original : current;
    const user = member ? author : { ...author, global_name: original };
    const displayed = formatAuthorName(user, member ? original : null, inGuild, webhook);
    if (!displayed || current === displayed) return false;
    if (renderedNames.size >= 4096) renderedNames.delete(renderedNames.keys().next().value!);
    renderedNames.set(key, { original, displayed });
    target[field] = displayed;
    return true;
}

function rewriteMessageNames(msg: Record<string, any>) {
    const patch: Record<string, any> = {};
    const inGuild = Boolean(msg.guild_id || msg.member);
    const id = msg.id;
    if (settings.store.messages && rewriteName(id + ":author", msg.author, msg.member, inGuild, Boolean(msg.webhook_id && !msg.interaction))) {
        if (msg.member) patch.member = msg.member;
        else patch.author = msg.author;
    }
    const ref = msg.referenced_message;
    if (settings.store.replies && ref?.author && rewriteName(id + ":reply", ref.author, ref.member, Boolean(ref.guild_id || inGuild || ref.member), Boolean(ref.webhook_id && !ref.interaction))) {
        patch.referenced_message = ref;
    }
    if (settings.store.mentions && Array.isArray(msg.mentions)) {
        for (const user of msg.mentions) {
            if (user?.id && rewriteName(id + ":" + user.id, user, user.member, inGuild, false)) patch.mentions = msg.mentions;
        }
    }
    return Object.keys(patch).length ? patch : undefined;
}

function refreshNames(channelId = SelectedChannelStore.getChannelId()) {
    if (!channelId) return;
    for (const message of MessageStore.getMessages(channelId, 256)) {
        if (!message?.id) continue;
        const patch = rewriteMessageNames(message);
        if (patch) updateMessage(channelId, message.id, patch);
    }
}

async function saveCustomNickname(userId: string, nickname: string): Promise<void> {
    const trimmed = nickname.trim().slice(0, 32).trim();
    if (trimmed) customNicknames[userId] = trimmed;
    else delete customNicknames[userId];
    await DataStore.set(CUSTOM_NICKNAMES_KEY, customNicknames);
    if (!running) return;
    refreshNames();
    settings.store.triggerNameRerender = !settings.store.triggerNameRerender;
}

migratePluginSetting("ShowMeYourName", "ignoreEffects", "ignoreGradients");
migratePluginSetting("ShowMeYourName", "animateEffects", "animateGradients");
migratePluginSetting("ShowMeYourName", "alwaysAnimateEffects", "alwaysShowEffects");

definePlugin({
    name: "ShowMeYourName",
    description: "Display any permutation of custom nicknames, friend nicknames, server nicknames, display names, and usernames in chat.",
    authors: [EquicordDevs.Etorix, Devs.Rini, Devs.TheKodeToad, Devs.sadan, Devs.prism, EquicordDevs.penguinwokrs],
    isVencord: true,
    isModified: true,
    tags: ["Appearance", "Customisation"],
    settings,

    contextMenus: {
        "user-context"(children, { userId }) {
            if (!userId || userId === UserStore.getCurrentUser()?.id) return;
            const group = findGroupChildrenByChildId("user-profile", children);
            const item = {
                id: "smyn-custom-nickname",
                label: customNicknames[userId] ? "Change SMYN Nickname" : "Add SMYN Nickname",
                onClick() {
                    const existing = customNicknames[userId];
                    const user = UserStore.getUser(userId);
                    const label = user?.global_name || user?.username || userId;
                    let draft = existing ?? "";
                    const buildBody = (): Equicord.UiNode => ({
                        type: "stack",
                        gap: 8,
                        children: [
                            { type: "text", text: "Set a custom SMYN nickname for this user. Make use of it by specifying {custom} in the SMYN template settings.", color: "muted" },
                            { type: "text", text: "SMYN Nickname", weight: 600 },
                            { type: "input", id: "smyn-nickname", value: draft, placeholder: label, action: "set-nickname" },
                            { type: "row", children: [{ type: "button", id: "smyn-reset", label: "Reset SMYN Nickname", variant: "secondary", size: "small", action: "reset" }] },
                        ],
                    });
                    const modal = openModal({
                        title: existing ? "Change SMYN Nickname" : "Add SMYN Nickname",
                        size: "sm",
                        body: buildBody(),
                        footer: [
                            { id: "smyn-save", label: "Save", variant: "primary", action: "save" },
                            { id: "smyn-cancel", label: "Cancel", variant: "secondary", action: "cancel" },
                        ],
                        async onAction(action, value) {
                            if (action === "set-nickname") {
                                draft = (value ?? "").slice(0, 32);
                                modal.update({ body: buildBody() });
                                return;
                            }
                            if (action === "reset") {
                                draft = "";
                                await saveCustomNickname(userId, "");
                                modal.update({ body: buildBody() });
                                return;
                            }
                            if (action === "save") await saveCustomNickname(userId, draft);
                            modal.close();
                        },
                    });
                },
            };
            if (group) group.push(item);
            else children.push([item]);
        },
    },

    async start() {
        running = true;
        const saved = await DataStore.get<Record<string, string>>(CUSTOM_NICKNAMES_KEY);
        if (!running) return;
        customNicknames = saved && typeof saved === "object" ? { ...saved } : {};
        if (Object.keys(customNicknames).length) refreshNames();
    },

    stop() {
        running = false;
        renderedNames.clear();
        customNicknames = {};
    },

    gateway: {
        READY() {
            renderedNames.clear();
        },
        "equicord:messages-loaded"({ channelId }: { channelId: string; }) {
            refreshNames(channelId);
        },
        "equicord:streamer-mode"() {
            refreshNames();
        },
        RELATIONSHIP_UPDATE() {
            refreshNames();
            settings.store.triggerNameRerender = !settings.store.triggerNameRerender;
        },
        RELATIONSHIP_REMOVE() {
            refreshNames();
        },
    },

    gatewayBefore: {
        MESSAGE_CREATE(msg: Record<string, any>) {
            if (rewriteMessageNames(msg)) return msg;
        },
        MESSAGE_UPDATE(msg: Record<string, any>) {
            if (rewriteMessageNames(msg)) return msg;
        },
        GUILD_MEMBER_ADD(member: Record<string, any>) {
            if (settings.store.memberList && rewriteMemberPrimaryName(member, true)) return member;
        },
        GUILD_MEMBER_UPDATE(member: Record<string, any>) {
            if (settings.store.memberList && rewriteMemberPrimaryName(member, true)) return member;
        },
        GUILD_MEMBERS_CHUNK(chunk: Record<string, any>) {
            if (!settings.store.memberList || !Array.isArray(chunk?.members)) return;
            let changed = false;
            for (const m of chunk.members) {
                if (rewriteMemberPrimaryName(m, true)) changed = true;
            }
            if (changed) return chunk;
        },
        GUILD_MEMBER_LIST_UPDATE(data: Record<string, any>) {
            if (!settings.store.memberList || !Array.isArray(data.ops)) return;
            let changed = false;
            for (const op of data.ops) {
                if (rewriteMemberPrimaryName(op.item?.member, true)) changed = true;
                for (const item of op.items ?? []) {
                    if (rewriteMemberPrimaryName(item.member, true)) changed = true;
                }
            }
            if (changed) return data;
        },
        PASSIVE_UPDATE_V1(data) {
            return rewritePassiveNames(data, data.members, data.voice_states);
        },
        PASSIVE_UPDATE_V2(data) {
            return rewritePassiveNames(data, data.updated_members, data.updated_voice_states);
        },
        VOICE_STATE_UPDATE(vs: Record<string, any>) {
            if (settings.store.voiceChannels && rewriteMemberPrimaryName(vs?.member, Boolean(vs?.guild_id))) return vs;
        },
        TYPING_START(ev: Record<string, any>) {
            if (settings.store.typingIndicator && rewriteMemberPrimaryName(ev?.member, Boolean(ev?.guild_id))) return ev;
        },
        MESSAGE_REACTION_ADD(ev: Record<string, any>) {
            if (settings.store.reactions && rewriteMemberPrimaryName(ev?.member, Boolean(ev?.guild_id))) return ev;
        },
    },
});
