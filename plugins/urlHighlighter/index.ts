import { refreshMessageAccessories } from "@api/MessageAccessories";
import { definePluginSettings } from "@api/Settings";
import * as Storage from "@api/Storage";
import { Devs } from "@utils/constants";
import { CODE_OR_SPOILER } from "@utils/inlineMarkdown";
import { createMessageDisplay } from "@utils/messageDisplay";
import definePlugin, { OptionType } from "@utils/types";

interface PatternEntry {
    pattern: string;
    color: string;
}

const DEFAULT_COLOR = "#eb7396";
const STORAGE_KEY = "patterns";
const URL_RE = /\[([^\[\]\n]*)\]\(<?(https?:\/\/(?:[^\s<>()]|\([^\s<>()]*\))+)>?(?: +"[^"\n]*")?\)|https?:\/\/(?:[^\s<>()*`]|\([^\s<>()]*\))+(?<![.,;:!?\]}"'])/gi;
const display = createMessageDisplay();

function loadPatterns(): PatternEntry[] {
    const raw = settings.store.patterns;
    if (!Array.isArray(raw)) return [];
    return raw.filter(
        (x): x is PatternEntry => Boolean(x && typeof x.pattern === "string"),
    );
}

function activePatterns() {
    return loadPatterns().filter(entry => entry.pattern.trim()).map(({ pattern, color }) => {
        const escaped = pattern.trim().replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".");
        return { regex: new RegExp(escaped, "i"), color };
    });
}

function linkTarget(link: string, label?: string, href?: string) {
    if (!href) return link.replace(/__$/, "");
    if (label === href || settings.store.highlightEmbeds) return href;
}

function highlightSegment(text: string, rules: ReturnType<typeof activePatterns>): string {
    return text.replace(URL_RE, (link, label, href, offset: number, full: string) => {
        const before = full.slice(Math.max(0, offset - 2), offset);
        const after = full.slice(offset + link.length);
        if (before === "](" || before.endsWith("<")) return link;
        if (before === "__" && (link.endsWith("__") || after.startsWith("__"))) return link;
        if (before === "**" && after.startsWith("**")) return link;
        const url = linkTarget(link, label, href);
        if (!url || !rules.some(rule => rule.regex.test(url))) return link;
        return settings.store.boldUrls ? `**${link}**` : `__${link}__`;
    });
}

function highlightText(text: string, rules: ReturnType<typeof activePatterns>): string {
    const parts = text.split(CODE_OR_SPOILER);
    return parts.map((part, idx) => (idx % 2 === 1 ? part : highlightSegment(part, rules))).join("");
}

const HTTP_RE = /https?:\/\//i;

function processMessage(msg: Record<string, any>): Record<string, any> | void {
    const rules = activePatterns();
    if (!rules.length) return;
    let changed = false;
    if (typeof msg?.content === "string" && HTTP_RE.test(msg.content)) {
        const next = highlightText(msg.content, rules);
        if (next !== msg.content) {
            msg.content = next;
            changed = true;
        }
    }
    if (settings.store.highlightEmbeds && Array.isArray(msg?.embeds)) {
        for (const embed of msg.embeds) {
            if (typeof embed?.description === "string" && HTTP_RE.test(embed.description)) {
                const next = highlightText(embed.description, rules);
                if (next !== embed.description) {
                    embed.description = next;
                    changed = true;
                }
            }
            if (Array.isArray(embed?.fields)) {
                for (const field of embed.fields) {
                    if (typeof field?.value === "string" && HTTP_RE.test(field.value)) {
                        const next = highlightText(field.value, rules);
                        if (next !== field.value) {
                            field.value = next;
                            changed = true;
                        }
                    }
                }
            }
        }
    }
    if (changed) return msg;
}

const settings = definePluginSettings({
    patterns: {
        type: OptionType.COMPONENT,
        onChange: () => refreshMessageAccessories(),
        default: [] as PatternEntry[],
        description: "URL patterns to highlight using glob patterns.",
        render: (): Equicord.UiNode => {
            const list = loadPatterns();
            return {
                type: "card",
                gap: 8,
                padding: 10,
                bordered: true,
                children: [
                    { type: "heading", title: "URL Patterns" },
                    ...list.map((entry, idx): Equicord.UiNode => ({
                        type: "row",
                        gap: 8,
                        children: [
                            { type: "input", id: `uh-pat-${idx}`, value: entry.pattern, placeholder: "*.example.com", action: `pattern:${idx}` },
                            { type: "color", id: `uh-col-${idx}`, value: entry.color, action: `color:${idx}` },
                            { type: "button", id: `uh-del-${idx}`, label: "", tooltip: "Remove", icon: "icons/Trash.svg", variant: "secondary", size: "small", action: `delete:${idx}` },
                        ],
                    })),
                    { type: "button", id: "uh-add", label: "Add New", icon: "icons/PlusSmall.svg", variant: "secondary", size: "small", action: "add" },
                ],
            };
        },
        onAction: (action, value) => {
            const list = loadPatterns();
            if (action === "add") {
                settings.store.patterns = [...list, { pattern: "", color: DEFAULT_COLOR }];
                return;
            }
            const match = /^(pattern|color|delete):(\d+)$/.exec(action);
            if (!match) return;
            const idx = Number(match[2]);
            if (!list[idx]) return;
            if (match[1] === "delete") list.splice(idx, 1);
            else if (match[1] === "pattern") list[idx] = { ...list[idx], pattern: value ?? "" };
            else if (value && /^#[0-9a-f]{6}$/i.test(value)) list[idx] = { ...list[idx], color: value.toLowerCase() };
            else return;
            settings.store.patterns = list;
        },
    },
    boldUrls: {
        onChange: () => refreshMessageAccessories(),
        type: OptionType.BOOLEAN,
        description: "Make highlighted URLs bold.",
        default: false,
    },
    highlightEmbeds: {
        onChange: () => refreshMessageAccessories(),
        type: OptionType.BOOLEAN,
        description: "Also highlight URLs in embed content.",
        default: false,
    },
});

definePlugin({
    name: "UrlHighlighter",
    description: "Highlights URLs in messages that match your patterns.",
    authors: [Devs.prism],
    tags: ["Appearance", "Customisation"],
    settings,

    start() {
        const saved = Storage.get<PatternEntry[]>(STORAGE_KEY, []);
        if (saved.length && !settings.store.patterns.length) {
            settings.store.patterns = saved;
            Storage.delete(STORAGE_KEY);
        }
    },

    stop() {
        display.restoreAll();
    },

    gatewayBefore: {
        MESSAGE_CREATE: processMessage,
        MESSAGE_UPDATE: processMessage,
    },
    gateway: display.gateway,
    renderMessageAccessory({ message, channelId, messageId }) {
        const original = typeof message.content === "string" ? message.content : "";
        const rules = activePatterns();
        const text = rules.length && HTTP_RE.test(original) ? highlightText(original, rules) : original;
        display.set(channelId, messageId, original, text);
        if (!rules.length) return null;
        const sources = [original];
        if (settings.store.highlightEmbeds) {
            for (const embed of message.embeds ?? []) {
                sources.push(embed.url, embed.description);
                for (const field of embed.fields ?? []) sources.push(field.value);
            }
        }
        const hosts = new Set<string>();
        const children: Equicord.UiNode[] = [];
        for (const source of sources) {
            if (typeof source !== "string") continue;
            const visible = source.replace(CODE_OR_SPOILER, " ");
            for (const match of visible.matchAll(URL_RE)) {
                const url = linkTarget(match[0], match[1], match[2]);
                if (!url) continue;
                const entry = rules.find(rule => rule.regex.test(url));
                if (!entry) continue;
                try {
                    const host = new URL(url).hostname;
                    if (!host || hosts.has(host)) continue;
                    hosts.add(host);
                    children.push({ type: "text", text: host, tooltip: url, color: entry.color || DEFAULT_COLOR, size: 12, weight: settings.store.boldUrls ? 700 : 400 });
                } catch {
                    continue;
                }
                if (children.length === 4) return { type: "row", gap: 6, children };
            }
        }
        return children.length ? { type: "row", gap: 6, children } : null;
    },
});
