import { addKeyListener, type KeyboardEvent, removeKeyListener } from "@api/Keyboard";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, Settings } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, PermissionStore, RelationshipStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { containsBlockedKeywords } from "@utils/blockedKeywords";
import { Devs, PermissionsBits } from "@utils/constants";
import { memberRoleEvents, memberRoles } from "@utils/memberRoles";
import { openModal } from "@utils/modal";
import { getDebugInfo, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const MentionOptions = {
    DISABLED: 0,
    ENABLED: 1,
    NO_REPLY_MENTION_PLUGIN: 2,
} as const;

const settings = definePluginSettings({
    shouldMention: {
        type: OptionType.SELECT,
        description: "Ping reply by default",
        options: [
            { label: "Follow NoReplyMention plugin (if enabled)", value: MentionOptions.NO_REPLY_MENTION_PLUGIN, default: true },
            { label: "Enabled", value: MentionOptions.ENABLED },
            { label: "Disabled", value: MentionOptions.DISABLED },
        ],
    },
    ignoreBlockedAndIgnored: {
        type: OptionType.BOOLEAN,
        description: "Ignore messages by blocked/ignored users when navigating",
        default: true,
    },
});

const roleEvents = memberRoleEvents();
const mac = getDebugInfo?.()?.os === "macos";
let modal: Equicord.CustomModalHandle | undefined;
let target: Record<string, any> | undefined;
let editing = false;
let busy = false;
let mention = false;
let draft = "";
let replyId: string | undefined;
let editId: string | undefined;
let replyDraft = "";

function close() {
    const previous = modal;
    modal = undefined;
    target = undefined;
    draft = "";
    replyId = editId = undefined;
    replyDraft = "";
    previous?.close();
}

function onKeyDown(event: KeyboardEvent) {
    if (busy || event.altKey || (mac ? !event.metaKey : !event.ctrlKey || event.metaKey)) return;
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    const channelId = SelectedChannelStore.getChannelId();
    const viewer = UserStore.getCurrentUser()?.id;
    if (!viewer || !channelId) return;
    const channel = ChannelStore.getChannel(channelId);
    if (!channel || (channel.guild_id && !PermissionStore.can(PermissionsBits.SEND_MESSAGES, channel))) return;
    let edit = event.shiftKey;
    const blocked = Settings.plugins.NoBlockedMessages;
    const keywords = Settings.plugins.BlockKeywords;
    const ignore = settings.store.ignoreBlockedAndIgnored;
    const hideIgnored = blocked?.alsoHideIgnoredUsers !== false;
    function suppressed(id: string | undefined, includeIgnored = hideIgnored) {
        if (!id) return false;
        const rel = RelationshipStore.getRelationship(id);
        return rel?.type === 2 || (includeIgnored && rel?.user_ignored);
    }
    const messages = MessageStore.getMessages(channelId, 100).filter(message => {
        const author = message.author?.id;
        if (!author || !message.id || message.deleted || (message.flags & 64) || ![0, 19].includes(message.type)) return false;
        if ((ignore || blocked?.enabled) && suppressed(author, ignore || hideIgnored)) return false;
        if (!blocked?.enabled) return true;
        if (author !== viewer && keywords?.enabled && keywords.ignoreBlockedMessages !== false && containsBlockedKeywords(message, keywords)) return false;
        if (suppressed(message.interaction?.user?.id ?? message.interaction_metadata?.user?.id)) return false;
        const ref = message.messageReference ?? message.message_reference;
        if (message.author.bot && ref?.message_id) {
            const command = message.referenced_message ?? MessageStore.getMessage(ref.channel_id ?? channelId, ref.message_id);
            if (suppressed(command?.author?.id)) return false;
        }
        return true;
    });
    const candidates = edit ? messages.filter(m => m.author.id === viewer && (m.content || m.attachments?.length)) : messages;
    const index = candidates.findIndex(m => m.id === (edit ? editId : replyId));
    let next: typeof target = candidates[index < 0 ? candidates.length - 1 : index + (event.key === "ArrowUp" ? -1 : 1)];
    if (!next && !modal) return;
    event.preventDefault();
    const restoreReply = !next && edit;
    if (restoreReply) {
        editId = undefined;
        if (!editing) return;
        next = messages.find(m => m.id === replyId);
        edit = false;
    }
    if (!next) return close();

    if (edit) {
        if (!editing) replyDraft = draft;
        editId = next.id;
        draft = next.content ?? "";
    } else {
        if (editing) draft = replyDraft;
        replyId = next.id;
    }
    editing = edit;
    target = next;
    const newReply = !edit && !restoreReply;
    if (newReply) mention = settings.store.shouldMention !== MentionOptions.DISABLED;
    if (newReply && settings.store.shouldMention === MentionOptions.NO_REPLY_MENTION_PLUGIN && Settings.plugins.NoReplyMention?.enabled) {
        const prefs = Settings.plugins.NoReplyMention;
        const users = String(prefs.userList ?? "").split(/[\s,]+/);
        const roles = String(prefs.roleList ?? "").split(/[\s,]+/);
        const current = memberRoles.get(channel.guild_id + ":" + next.author.id);
        const member = current === undefined && channel.guild_id && roles.some(Boolean) && GuildStore.getGuild(channel.guild_id)?.members?.find(
            (m: any) => (m.user?.id ?? m.user_id) === next.author.id
        );
        const assigned = current === undefined ? member?.roles ?? next.member?.roles : current;
        const listed = users.includes(next.author.id) || Boolean(channel.guild_id && assigned?.some((id: string) => roles.includes(id)));
        mention = (prefs.shouldPingListed ?? true) === listed;
    }
    const title = edit ? "Edit Message" : `Reply to ${next.author.global_name || next.author.username || next.author.id}`;
    const children: Equicord.UiNode[] = [];
    if (!edit) children.push({ type: "text", text: next.content?.slice(0, 240) || "Attachment", color: "muted" });
    children.push({ type: "input", id: edit ? `edit-${next.id}` : "reply", value: draft, multiline: true, action: "draft" });
    const dmToggle = (channel.type === 1 || channel.type === 3)
        && Settings.plugins.NoReplyMention?.enabled && Settings.plugins.NoReplyMention.dmMentionToggle !== false;
    if (!edit && (channel.guild_id || dmToggle) && next.author.id !== viewer) {
        children.push({ type: "switch", id: `ping-${next.id}`, label: "Mention author", value: mention, action: "mention" });
    }
    const body: Equicord.UiNode = { type: "stack", gap: 8, children };
    const footer: Equicord.CustomModalFooterButton[] = [
        { id: "cancel", label: "Cancel", variant: "secondary", action: "cancel" },
        { id: "submit", label: edit ? "Save" : "Reply", variant: "primary", action: "submit" },
    ];
    if (modal) {
        modal.update({ title, body, footer });
        return;
    }
    const handle = openModal({
        title, body, footer,
        onClose() {
            if (modal !== handle) return;
            modal = undefined;
            close();
        },
        async onAction(action, value) {
            if (modal !== handle || !target || busy) return;
            if (action === "cancel") return close();
            if (action === "draft") {
                draft = value ?? "";
                return;
            }
            if (action === "mention") {
                mention = !mention;
                return;
            }
            if (action !== "submit" || !draft.trim()) return;
            const current = MessageStore.getMessage(channelId, target.id);
            if (viewer !== UserStore.getCurrentUser()?.id || channelId !== SelectedChannelStore.getChannelId()
                || !current || current.deleted || current.author?.id !== target.author.id || (editing && current.author.id !== viewer)) return close();
            if (editing && current.content !== target.content) {
                showToast?.("The message changed. Reopen it before editing.", "warning");
                return;
            }
            busy = true;
            try {
                const url = `/channels/${channelId}/messages`;
                if (editing) await RestAPI.patch({ url: `${url}/${target.id}`, body: { content: draft } });
                else await RestAPI.post({
                    url,
                    body: {
                        content: draft,
                        message_reference: { channel_id: channelId, message_id: target.id },
                        allowed_mentions: { parse: ["users", "roles", "everyone"], replied_user: mention && target.author.id !== viewer },
                    },
                });
                if (modal === handle) close();
            } catch {
                showToast?.(editing ? "Could not edit message." : "Could not reply.", "danger");
            } finally {
                busy = false;
            }
        },
    });
    modal = handle;
}

definePlugin({
    name: "QuickReply",
    description: "Reply to (ctrl + up/down) and edit (ctrl + shift + up/down) messages via keybinds",
    tags: ["Chat", "Shortcuts"],
    authors: [Devs.fawn, Devs.Ven, Devs.pylix],
    isVencord: true,
    settings,
    start() {
        addKeyListener("keydown", onKeyDown);
    },
    stop() {
        removeKeyListener("keydown", onKeyDown);
        memberRoles.clear();
        close();
    },
    gateway: {
        ...roleEvents,
        "equicord:channel-select": close,
        READY(data, event) {
            roleEvents.READY(data, event);
            close();
        },
        MESSAGE_DELETE({ id }: { id: string }) {
            if (id === target?.id) close();
        },
        MESSAGE_DELETE_BULK({ ids }: { ids: string[] }) {
            if (target && ids?.includes(target.id)) close();
        },
    },
});
