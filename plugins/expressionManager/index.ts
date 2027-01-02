import { addContextMenuItem } from "@api/ContextMenu";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, PermissionStore, SelectedChannelStore } from "@api/Stores";
import { copyToClipboard } from "@utils/clipboard";
import { Devs, PermissionsBits } from "@utils/constants";
import { confirmAction, openModal } from "@utils/modal";
import { openExternal, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";
import { getContextMessage } from "../viewRaw/messageContext";

const STICKER_EXT_MAP: Record<number, string> = {
    1: "png",
    2: "png",
    3: "json",
    4: "gif",
};

const CUSTOM_EMOJI_RE = /<a?:(\w+)(?:~\d+)?:(\d{17,20})>|https:\/\/cdn\.discordapp\.com\/emojis\/(\d{17,20})\.[\w?&=%-]*/g;

interface Expression {
    id: string;
    name: string;
    formatType: number;
    tags?: string;
    description?: string;
}

interface FoundExpression extends Expression {
    kind: "emojis" | "stickers";
    url: string;
    guildId?: string;
}

const expressions = new WeakMap<Equicord.ContextMenuContext, FoundExpression | null>();

function formatEmojiUrl(id: string): string {
    return `https://cdn.discordapp.com/emojis/${id}.webp?size=128&lossless=true&animated=true`;
}

function formatStickerUrl(id: string, formatType: number, size = 512): string {
    return `https://media.discordapp.net/stickers/${id}.${STICKER_EXT_MAP[formatType] ?? "png"}?size=${size}&lossless=true&animated=true`;
}

function extractMessageEmojis(msg: Record<string, any> | undefined, selected?: string): { id: string; name: string; }[] {
    if (selected) {
        for (const guild of GuildStore.getGuilds()) {
            const emoji = guild.emojis?.find((item: any) => item?.id === selected);
            if (emoji?.name) return [{ id: selected, name: emoji.name }];
        }
    }
    if (!msg) return [];
    const found = new Map<string, string>();
    const content = typeof msg.content === "string" ? msg.content : "";
    for (const match of content.matchAll(CUSTOM_EMOJI_RE)) {
        const id = match[2] || match[3];
        if (!id || (selected && selected !== id) || found.has(id)) continue;
        const name = match[1] || URL.parse(match[0])?.searchParams.get("name") || "FakeNitroEmoji";
        found.set(id, name);
    }
    if (Array.isArray(msg.reactions)) {
        for (const r of msg.reactions) {
            const id = r?.emoji?.id ? String(r.emoji.id) : "";
            if (id && (!selected || selected === id) && r.emoji.name) found.set(id, String(r.emoji.name));
        }
    }
    return [...found.entries()].map(([id, name]) => ({ id, name }));
}

function extractMessageStickers(msg: Record<string, any> | undefined): Expression[] {
    if (!msg || !Array.isArray(msg.sticker_items)) return [];
    const out: Expression[] = [];
    for (const s of msg.sticker_items) {
        const id = s?.id ? String(s.id) : "";
        const formatType = Number(s?.format_type ?? 1);
        if (!id || formatType === 3) continue;
        out.push({ id, name: String(s.name || id), formatType });
    }
    return out;
}

async function cloneSticker(item: Expression) {
    let details;
    for (const guild of GuildStore.getGuilds()) {
        details = guild.stickers?.find((s: any) => s?.id === item.id);
        if (details) break;
    }
    details ??= await RestAPI.get(`/stickers/${item.id}`).then(res => res.body).catch(() => null);
    const sticker = {
        ...item,
        name: details?.name ?? item.name,
        formatType: details?.format_type ?? item.formatType,
        tags: details?.tags,
        description: details?.description,
    };
    if (sticker.formatType === 3) return;
    openExpressionModal(formatStickerUrl(sticker.id, sticker.formatType, 128), sticker.name, { clone: sticker });
}

function hasStickerSlot(guild: Record<string, any>) {
    const tier = guild.premium_tier;
    const limit = tier === 3 && guild.features?.includes("MORE_STICKERS") ? 120 : [5, 15, 30, 60][tier] ?? 5;
    return (guild.stickers?.length ?? 0) < limit;
}

function openExpressionModal(url: string, name: string, { target, clone }: { target?: FoundExpression; clone?: Expression; } = {}) {
    const sticker = !!clone || target?.kind === "stickers";
    const guilds = target ? [] : GuildStore.getGuilds().filter(guild =>
        PermissionStore.can(PermissionsBits.CREATE_GUILD_EXPRESSIONS, guild) && (!clone || hasStickerSlot(guild)),
    );
    if (clone) guilds.sort((a, b) => a.name.localeCompare(b.name));
    const current = ChannelStore.getChannel(SelectedChannelStore.getChannelId() ?? "")?.guild_id;
    let guildId = target?.guildId ?? guilds.find(guild => guild.id === current)?.id ?? guilds[0]?.id;
    let saving = false;
    const children: Equicord.UiNode[] = [{ type: "image", src: url, size: 96 }];
    if (!target) {
        children.push({
            type: "select",
            id: "guild",
            action: "guild",
            value: guildId ?? "",
            options: guilds.map(guild => ({ label: guild.name, value: guild.id })),
        });
    }
    children.push({ type: "input", id: "name", action: "name", value: name, placeholder: "Name" });
    const modal = openModal({
        title: clone ? `Clone ${name}` : sticker ? "Edit Sticker" : target ? "Edit Emoji" : "Upload as Emoji",
        body: { type: "stack", gap: 8, children },
        footer: [{ label: target ? "Save" : clone ? "Clone" : "Upload", action: "save", variant: "primary" }],
        async onAction(action, value) {
            if (saving) return;
            if (action === "name") name = (value ?? "").trim();
            if (action === "guild") guildId = value;
            if (action !== "save") return;
            const guild = guildId && GuildStore.getGuild(guildId);
            if (!guild || !PermissionStore.can(target ? PermissionsBits.MANAGE_GUILD_EXPRESSIONS : PermissionsBits.CREATE_GUILD_EXPRESSIONS, guild)) {
                showToast?.("Select a server where you can manage this expression.", "danger");
                return;
            }
            if (clone && !hasStickerSlot(guild)) {
                showToast?.("This server has no free sticker slots.", "danger");
                return;
            }
            if (sticker ? name.length < 2 || name.length > 30 : !/^[a-zA-Z0-9_]{2,32}$/.test(name)) {
                showToast?.(sticker ? "Invalid sticker name." : "Invalid emoji name.", "danger");
                return;
            }
            saving = true;
            try {
                if (target?.guildId) {
                    await RestAPI.patch({ url: `/guilds/${target.guildId}/${target.kind}/${target.id}`, body: { name } });
                } else if (clone) {
                    const limit = 512 * 1024;
                    const ext = STICKER_EXT_MAP[clone.formatType] ?? "png";
                    let file;
                    for (let size = 4096; size >= 16; size /= 2) {
                        const response = await fetch(formatStickerUrl(clone.id, clone.formatType, size));
                        if (!response.ok) throw new Error(`Failed to fetch sticker (${response.status}).`);
                        if (Number(response.headers.get("content-length")) > limit) continue;
                        const bytes = await response.bytes();
                        if (!bytes.length || bytes.length > limit) continue;
                        file = { filename: `sticker.${ext}`, contentType: `image/${ext}`, bytes };
                        break;
                    }
                    if (!file) throw new Error("Sticker exceeds 512 KiB.");
                    await RestAPI.post({
                        url: `/guilds/${guildId}/stickers`,
                        body: { name, tags: clone.tags ?? "👻", description: clone.description ?? "" },
                        file,
                    });
                } else {
                    const response = await fetch(url);
                    const type = response.headers.get("content-type")?.split(";")[0];
                    if (!response.ok || !type || !/^image\/(png|jpeg|gif|webp)$/.test(type)) throw new Error("Invalid image.");
                    const bytes = await response.bytes();
                    await RestAPI.post({ url: `/guilds/${guildId}/emojis`, body: { name, image: `data:${type};base64,${bytes.toBase64()}` } });
                }
                showToast?.(target ? "Expression updated." : clone ? `Successfully cloned ${name} to ${guild.name}!` : "Emoji uploaded!", "success");
                modal.close();
            } catch (error) {
                showToast?.(String(error), "critical");
            } finally {
                saving = false;
            }
        },
    });
}

function expressionAction(run: (target: FoundExpression) => void, mode: "edit" | "delete" | "clone" | "sticker") {
    return (context: Equicord.ContextMenuContext) => {
        const { emojiId, stickerId } = context;
        const id = stickerId ?? emojiId;
        if (!id || (mode === "sticker" && !stickerId)) return null;
        if (!expressions.has(context)) {
            const kind = stickerId ? "stickers" : "emojis";
            let resolved: FoundExpression | null = null;
            for (const guild of GuildStore.getGuilds()) {
                if (!Array.isArray(guild[kind])) continue;
                const item = guild[kind].find((entry: any) => String(entry?.id) === id);
                if (!item) continue;
                const formatType = Number(item.format_type ?? 1);
                resolved = {
                    kind,
                    id,
                    name: item.name || id,
                    url: stickerId ? formatStickerUrl(id, formatType) : formatEmojiUrl(id),
                    guildId: guild.id,
                    formatType,
                };
                break;
            }
            if (!resolved) {
                resolved = {
                    kind,
                    id,
                    name: stickerId ? `sticker_${id.slice(-4)}` : `emoji_${id.slice(-4)}`,
                    url: stickerId ? formatStickerUrl(id, 1) : formatEmojiUrl(id),
                    formatType: 1,
                };
            }
            expressions.set(context, resolved);
        }
        const target = expressions.get(context);
        if (!target || (mode === "sticker" && target.formatType === 3)) return null;
        if (mode === "clone" && stickerId) {
            return target.formatType === 3 ? null : { label: "Clone Sticker", onClick: () => cloneSticker(target) };
        }
        if (mode === "edit" || mode === "delete") {
            if (!target.guildId || !PermissionStore.can(PermissionsBits.MANAGE_GUILD_EXPRESSIONS, GuildStore.getGuild(target.guildId))) return null;
            return { label: (mode === "edit" ? "Edit " : "Delete ") + (stickerId ? "Sticker" : "Emoji"), onClick: () => run(target) };
        }
        return { onClick: () => run(target) };
    };
}

const cleanups: (() => void)[] = [];

function clearMenus(): void {
    while (cleanups.length) cleanups.pop()?.();
}

function registerMenus(): void {
    clearMenus();

    for (const nav of ["expression-picker", "image-context"]) {
        cleanups.push(addContextMenuItem(nav, {
            icon: "icons/ReactionPlus.svg",
            id: "vc-em-clone",
            label: "Clone Emoji",
            render: expressionAction(target => openExpressionModal(target.url, target.name), "clone"),
        }));
    }

    if (settings.store.stickerCopyAndOpen) {
        cleanups.push(
            addContextMenuItem("expression-picker", {
                icon: "icons/Link.svg",
                id: "vc-copy-sticker-link",
                label: "Copy Sticker Link",
                render: expressionAction(target => {
                    if (copyToClipboard?.(target.url)) showToast?.("Link copied!", "success");
                }, "sticker"),
            }),
            addContextMenuItem("expression-picker", {
                icon: "icons/LinkExternalSmall.svg",
                id: "vc-open-sticker-link",
                label: "Open Sticker Link",
                render: expressionAction(target => {
                    openExternal?.(target.url);
                }, "sticker"),
            }),
        );
    }

    if (settings.store.editAndDelete) {
        cleanups.push(
            addContextMenuItem("expression-picker", {
                icon: "icons/Pencil.svg",
                id: "vc-em-edit",
                label: "Edit Expression",
                render: expressionAction(target => openExpressionModal(target.url, target.name, { target }), "edit"),
            }),
            addContextMenuItem("expression-picker", {
                icon: "icons/Trash.svg",
                id: "vc-em-delete",
                label: "Delete Expression",
                danger: true,
                render: expressionAction(target => {
                    if (!target.guildId || !PermissionStore.can(PermissionsBits.MANAGE_GUILD_EXPRESSIONS, GuildStore.getGuild(target.guildId))) return;
                    const kindLabel = target.kind === "emojis" ? "Emoji" : "Sticker";
                    confirmAction({
                        title: `Delete ${target.name}`,
                        body: `Are you sure you want to delete this ${kindLabel.toLowerCase()}?`,
                        confirmText: "Delete",
                        onConfirm() {
                            void RestAPI.del(`/guilds/${target.guildId}/${target.kind}/${target.id}`)
                                .then(() => showToast?.(`${kindLabel} deleted successfully.`, "success"))
                                .catch(() => showToast?.(`Failed to delete ${kindLabel}`, "critical"));
                        },
                    });
                }, "delete"),
            }),
        );
    }

    cleanups.push(
        addContextMenuItem("message", {
            icon: "icons/ReactionPlus.svg",
            id: "vc-em-msg-clone-emoji",
            label: "Clone Emoji",
            render(context) {
                if (!context.channelId || !context.messageId || context.stickerId || context.attachmentId) return null;
                const raw = MessageStore.getMessage(context.channelId, context.messageId);
                const msg = raw?.message_snapshots?.[0]?.message ?? raw;
                const emojis = extractMessageEmojis(msg, context.emojiId);
                if (!emojis.length) return null;
                if (emojis.length === 1) {
                    const [e] = emojis;
                    return {
                        label: `Clone :${e.name}:`,
                        onClick: () => openExpressionModal(formatEmojiUrl(e.id), e.name),
                    };
                }
                return {
                    label: "Clone Emoji",
                    children: emojis.map(e => ({
                        id: `vc-em-msg-clone-${e.id}`,
                        label: `:${e.name}:`,
                        onClick: () => openExpressionModal(formatEmojiUrl(e.id), e.name),
                    })),
                };
            },
        }),
    );

    for (const action of ["clone", "copy", "open"]) {
        if (action !== "clone" && !settings.store.stickerCopyAndOpen) continue;
        const id = `vc-em-msg-${action}-sticker`;
        cleanups.push(addContextMenuItem("message", {
            icon: action === "clone" ? "icons/ReactionPlus.svg" : action === "copy" ? "icons/Link.svg" : "icons/LinkExternalSmall.svg",
            id,
            label: action === "clone" ? "Clone Sticker" : action === "copy" ? "Copy Sticker Link" : "Open Sticker Link",
            render(context) {
                if (!context.channelId || !context.messageId || context.emojiId || context.attachmentId) return null;
                const raw = MessageStore.getMessage(context.channelId, context.messageId);
                const msg = raw?.message_snapshots?.[0]?.message ?? raw;
                const stickers = extractMessageStickers(msg).filter(s => !context.stickerId || s.id === context.stickerId);
                if (!stickers.length) return null;
                const children = stickers.map(sticker => ({
                    id: `${id}-${sticker.id}`,
                    label: sticker.name,
                    onClick() {
                        if (action === "clone") return cloneSticker(sticker);
                        const url = formatStickerUrl(sticker.id, sticker.formatType);
                        if (action === "open") openExternal?.(url);
                        else if (copyToClipboard?.(url)) showToast?.("Link copied!", "success");
                    },
                }));
                return children.length === 1 ? { onClick: children[0].onClick } : { children };
            },
        }));
    }

    for (const nav of ["message", "image-context"]) {
        cleanups.push(addContextMenuItem(nav, {
            icon: "icons/ImagePlus.svg",
            id: "vc-em-upload-as-emoji",
            label: "Upload as Emoji",
            render(context) {
                if (context.emojiId || context.stickerId) return null;
                const { attachmentId, messageId } = context;
                if (nav === "image-context" && !attachmentId) return null;
                const channelId = context.channelId ?? SelectedChannelStore.getChannelId();
                if (!channelId || (!attachmentId && !messageId)) return null;
                const findImage = (raw?: Record<string, any>) => {
                    const message = raw?.message_snapshots?.[0]?.message ?? raw;
                    return message?.attachments?.find((item: any) =>
                        (!attachmentId || item?.id === attachmentId)
                        && typeof item?.url === "string"
                        && (item.content_type
                            ? /^image\//i.test(item.content_type)
                            : /\.(?:png|jpe?g|gif|webp)(?:\?|$)/i.test(item.url)),
                    );
                };
                const cached = messageId ? MessageStore.getMessage(channelId, messageId) : undefined;
                let image = findImage(cached);
                if (!messageId) {
                    for (const message of MessageStore.getMessages(channelId)) {
                        image = findImage(message);
                        if (image) break;
                    }
                }
                if (!image && (cached || !messageId || !attachmentId)) return null;
                return {
                    async onClick() {
                        const img = image ?? findImage(await getContextMessage({ channelId, messageId }));
                        if (!img) {
                            showToast?.("Image attachment unavailable.", "warning");
                            return;
                        }
                        const name = String(img.filename ?? "").replace(/\.[^.]+$/, "").replace(/[^a-zA-Z0-9_]/g, "_").slice(0, 32) || "emoji";
                        openExpressionModal(img.url, name);
                    },
                };
            },
        }));
    }
}

const settings = definePluginSettings({
    editAndDelete: {
        type: OptionType.BOOLEAN,
        description: 'Add "Edit" and "Delete" options to the expression picker context menu',
        default: true,
        onChange: () => registerMenus(),
    },
    stickerCopyAndOpen: {
        type: OptionType.BOOLEAN,
        description: 'Add "Copy Sticker Link" and "Open Sticker Link" options to the sticker context menu',
        default: true,
        onChange: () => registerMenus(),
    },
    recents: {
        type: OptionType.BOOLEAN,
        description: 'Add "Remove from Recents" option to the context menu of frequently used expressions',
        default: true,
        disabled: true,
    },
});

definePlugin({
    name: "ExpressionManager",
    description: "Clone Emotes & Stickers. Adds context menu options to quickly clone, edit, or delete them. Also adds Copy & Save options for stickers",
    tags: ["Emotes", "Servers"],
    authors: [Devs.Ven, Devs.Nuckyz, Devs.scattagain, Devs.sadan],
    isVencord: true,
    settings,

    start() {
        registerMenus();
    },

    stop() {
        clearMenus();
    },
});
