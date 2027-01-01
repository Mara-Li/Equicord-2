import { addMessageAccessory, refreshMessageAccessories, removeMessageAccessory } from "@api/MessageAccessories";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, GuildStore } from "@api/Stores";
import { EquicordDevs } from "@utils/constants";
import { inlineMarkdown } from "@utils/inlineMarkdown";
import definePlugin, { OptionType } from "@utils/types";

import { parseTables } from "./parser";

const raw = new Set<string>();

const settings = definePluginSettings({
    hideToggle: {
        type: OptionType.BOOLEAN,
        default: true,
        description: "Hide the Table/Raw toggle and always show rendered tables.",
        onChange() {
            raw.clear();
            refreshMessageAccessories();
        },
    },
});

definePlugin({
    name: "MarkdownTables",
    description: "Render GitHub-style markdown tables in Discord messages.",
    tags: ["Chat", "Appearance"],
    authors: [EquicordDevs.yafyx],
    settings,
    start() {
        addMessageAccessory("MarkdownTables", ({ message, messageId, channel, channelId }) => {
            if (typeof message.content !== "string") return null;
            const tables = parseTables(message.content);
            if (!tables.length) return null;
            const guildId = channel?.guild_id ?? ChannelStore.getChannel(channelId)?.guild_id ?? message.guild_id;
            const roles = guildId && message.content.includes("<@&") ? GuildStore.getGuild(guildId)?.roles : undefined;
            const mentions = Array.isArray(message.mentions) ? message.mentions : [];
            const nodes: Equicord.UiNode[] = [];
            let remaining = 256;
            for (const { start, header, align, rows } of tables) {
                remaining -= align.length * rows.length;
                if (remaining < 0) break;
                if (!settings.store.hideToggle) {
                    const hidden = raw.has(`${messageId}:${start}`);
                    nodes.push({
                        type: "button",
                        id: `table-${messageId}-${start}`,
                        label: hidden ? "Table" : "Raw",
                        size: "small",
                        variant: "secondary",
                        action: String(start),
                    });
                    if (hidden) continue;
                }
                const widths = align.map(() => 48);
                const cells = rows.map((row, index) => align.map((_, column) => {
                    const cell = row[column] ?? "";
                    const heading = header && !index;
                    const { nodes, width } = cell.includes("\n") ? {
                        nodes: [{ type: "markdown" as const, text: cell, size: 13, weight: heading ? 600 : 400 }],
                        width: Math.max(...cell.split("\n").map(line => line.length * 8)),
                    } : inlineMarkdown(cell, { guildId, roles, mentions, size: 13, header: heading });
                    widths[column] = Math.min(240, Math.max(widths[column], width + 8));
                    return nodes;
                }));
                const children: Equicord.UiNode[] = [];
                for (const [index, row] of cells.entries()) {
                    if (index) children.push({ type: "divider" });
                    children.push({
                        type: "row",
                        gap: 10,
                        children: align.map((justify, column) => ({
                            type: "row", gap: 0, width: widths[column], justify, children: row[column],
                        })),
                    });
                }
                const scrollWidth = widths.reduce((sum, width) => sum + width, 0) + (widths.length - 1) * 10 + 18;
                nodes.push({ type: "card", gap: 5, scrollWidth, children });
            }
            return nodes;
        }, undefined, ({ action, messageId }) => {
            if (!messageId || !action || settings.store.hideToggle) return;
            const key = `${messageId}:${action}`;
            if (!raw.delete(key)) {
                if (raw.size >= 512) raw.delete(raw.values().next().value!);
                raw.add(key);
            }
            refreshMessageAccessories(messageId);
        });
    },
    stop() {
        raw.clear();
        removeMessageAccessory("MarkdownTables");
    },
});
