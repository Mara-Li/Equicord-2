import { ChannelStore, GuildStore, PermissionStore } from "@api/Stores";
import { PermissionsBits } from "@utils/constants";
import { avatarUrlFor } from "@utils/mentionAccessory";

export const CODE_OR_SPOILER = /(\|\|[\s\S]*?(?:\|\||$)|`{3}[\s\S]*?(?:`{3}|$)|``[^\n]*?``|`[^`\n]*`)/g;

interface InlineContext {
    guildId?: string;
    roles?: { id: string; name?: string }[];
    mentions: Record<string, any>[];
    size: number;
    header?: boolean;
    color?: string;
}

export function inlineMarkdown(content: string, { guildId, roles, mentions, size, header, color }: InlineContext) {
    const nodes: Equicord.UiNode[] = [];
    let width = 0;
    const tokens = [...content.matchAll(/\\.|``([^\n]*?)``|`([^`\n]*)`|\*\*|<@!?(\d{1,20})>|<(a?):(\w+):(\d{1,20})>|<(#|@&)(\d{1,20})>|$/g)];
    if (tokens.length > 128) return { nodes: [{ type: "text" as const, text: content, size }], width: content.length * 8 };
    const lastBold = tokens.findLastIndex(token => token[0] === "**");
    let bold = false;
    let cursor = 0;
    for (const [i, token] of tokens.entries()) {
        const [match, double, single, userId, animated, name, emojiId, kind, id] = token;
        if (match.startsWith("\\") || (i === lastBold && !bold)) continue;
        const plain = content.slice(cursor, token.index);
        if (plain || !content) {
            const weight = bold || header ? 600 : 400;
            nodes.push({ type: plain.includes("<t:") ? "markdown" : "text", text: plain, size, weight, color });
            width += plain.length * 8;
        }
        if (!match) break;
        cursor = token.index + match.length;
        if (match === "**") {
            bold = !bold;
        } else if (userId) {
            const user = mentions.find(mention => mention?.id === userId);
            const display = avatarUrlFor(userId, user).name;
            nodes.push({ type: "user_mention", userId, name: display });
            width += (display.length + 2) * 8;
        } else if (kind) {
            let text = match;
            if (kind === "@&") {
                const role = Array.isArray(roles) ? roles.find(r => r?.id === id) : undefined;
                if (role?.name) text = `@${role.name}`;
            } else {
                const target = ChannelStore.getChannel(id);
                if (target?.name && guildId && target.guild_id === guildId && PermissionStore.can(PermissionsBits.VIEW_CHANNEL, target)) {
                    text = `#${target.name}`;
                }
            }
            nodes.push({ type: "text", text, size, color: text === match ? "text" : "link" });
            width += text.length * 8;
        } else if (emojiId) {
            nodes.push({
                type: "image", size: 18, radius: 0, tooltip: `:${name}:`, animated: !!animated,
                src: `https://cdn.discordapp.com/emojis/${emojiId}.${animated ? "gif" : "png"}?size=32`,
            });
            width += 18;
        } else {
            const text = double ?? single;
            nodes.push({ type: "code", inline: true, text, size });
            width += text.length * 8 + 4;
        }
    }
    return { nodes, width };
}

export function messageMarkdown(text: string, guildId: string | undefined, mentions: unknown, size: number, color?: string): Equicord.UiNode {
    const roles = guildId && text.includes("<@&") ? GuildStore.getGuild(guildId)?.roles : undefined;
    const context = { guildId, roles, mentions: Array.isArray(mentions) ? mentions : [] };
    const blocks: Equicord.UiNode[] = [];
    let remaining = 128;
    const lines = text.replace(/\r\n/g, "\n").matchAll(/\x60{3}(?:([\w+-]*)\n)?([\s\S]*?)(?:\n?\x60{3}|$)\n?|([^\n]*)\n?/g);
    for (const [match, language, code, line] of lines) {
        if (!match) break;
        if (remaining <= 0) return { type: "text", text, size, color };
        if (code != null) {
            blocks.push({ type: "code", text: code, size, language: language === "json" ? "json" : undefined });
            remaining--;
            continue;
        }
        const heading = /^(#{1,3}) +(.+)$/.exec(line);
        const { nodes } = inlineMarkdown(heading?.[2] ?? (line || " "), {
            ...context, color, size: heading ? size + 8 - heading[1].length * 2 : size, header: !!heading,
        });
        remaining -= nodes.length;
        if (remaining < 0) return { type: "text", text, size, color };
        blocks.push(nodes.length === 1 ? nodes[0] : { type: "row", gap: 0, wrap: true, children: nodes });
    }
    if (!blocks.length) return { type: "text", text, size, color };
    return blocks.length === 1 ? blocks[0] : { type: "stack", gap: 2, children: blocks };
}

const IS_COMPONENTS_V2 = 1 << 15;

export function componentPreview(message: Record<string, any>) {
    if (!(message.flags & IS_COMPONENTS_V2)) return;
    const pending = Array.isArray(message.components) ? message.components.slice(0, 40).reverse() : [];
    const parts: (string | { file: Record<string, any>; media: boolean })[] = [];
    const attachments = new Map<string, Record<string, any>>();
    if (Array.isArray(message.attachments)) {
        for (const file of message.attachments) {
            if (file?.id) attachments.set(file.id, file);
            if (file?.filename) attachments.set("attachment://" + file.filename, file);
        }
    }
    let spoiler = false;
    for (let remaining = 40; pending.length && remaining > 0; remaining--) {
        const component = pending.pop();
        if (!component) continue;
        if (component.spoiler) {
            spoiler = true;
            continue;
        }
        if (component.type === 10 && typeof component.content === "string" && component.content) {
            parts.push(component.content);
        } else if (component.type === 9 || component.type === 17) {
            if (component.accessory?.type === 11) pending.push(component.accessory);
            if (Array.isArray(component.components)) pending.push(...component.components.slice(0, remaining).reverse());
        } else if (component.type === 11 || component.type === 12 || component.type === 13) {
            const items = component.type === 12 ? component.items : [component];
            if (!Array.isArray(items)) continue;
            for (const item of items.slice(0, 10)) {
                const ref = component.type === 13 ? item?.file : item?.media;
                const file = attachments.get(ref?.attachment_id ?? ref?.url) ?? ref;
                if (item?.spoiler || ref?.spoiler || file?.spoiler || file?.filename?.startsWith?.("SPOILER_")) {
                    spoiler = true;
                    continue;
                }
                if (!file) continue;
                const media = component.type !== 13;
                if (media || typeof file.filename === "string") parts.push({ file, media });
            }
        }
    }
    return { parts, spoiler };
}

export function messagePreview(message: Record<string, any>): string {
    const components = componentPreview(message);
    if (components) {
        const text: string[] = [];
        let filename, media;
        for (const part of components.parts) {
            if (typeof part === "string") text.push(inlineReply({ ...message, content: part }));
            else if (part.media) media ??= part.file.filename;
            else filename ??= part.file.filename;
        }
        return text.join("\n") || filename || media || (components.spoiler ? "[spoiler]" : "");
    }
    const text = inlineReply(message);
    if (text) return text;
    const file = message.attachments?.[0];
    if (file) return file.spoiler || file.filename?.startsWith?.("SPOILER_") ? "[spoiler]" : String(file.filename || "Attachment");
    const embed = message.embeds?.[0];
    if (embed) return embed.spoiler ? "[spoiler]" : inlineReply({ ...message, content: embed.title || embed.description }) || "Embed";
    const sticker = message.sticker_items?.[0];
    return sticker ? String(sticker.name || "Sticker") : "";
}

export function inlineReply(message: Record<string, any>, parts?: Equicord.MemberListDecoration["inline"]) {
    const text = String(message.content ?? "").replace(/\|\|[\s\S]*?(?:\|\||$)/g, "[spoiler]").trim();
    if (!text || !/[<*`#]/.test(text)) return text;
    const guildId = message.channel_id ? ChannelStore.getChannel(message.channel_id)?.guild_id : message.guild_id;
    function plainText(node: Equicord.UiNode): string {
        if (node.type === "stack") return node.children.map((line, index) => {
            if (index) parts?.push({ text: " " });
            return plainText(line);
        }).join("\n");
        if (node.type === "row") return node.children.map(plainText).join("");
        if (node.type === "image") {
            const text = node.tooltip ?? "";
            parts?.push({ text, emoji: node.src });
            return text;
        }
        const text = node.type === "user_mention" ? "@" + (node.name || node.userId)
            : node.type === "text" || node.type === "markdown" || node.type === "code" ? node.text : "";
        parts?.push({ text, bold: "weight" in node && node.weight === 600 });
        return text;
    }
    return plainText(messageMarkdown(text, guildId, message.mentions, 13));
}
