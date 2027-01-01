import { definePluginSettings } from "@api/Settings";
import { registerStyle, unregisterStyle } from "@api/Styles";
import { EquicordDevs } from "@utils/constants";
import { type GoogleFontResult, searchGoogleFonts } from "@utils/googleFonts";
import definePlugin, { OptionType } from "@utils/types";

const STYLE_ID = "font-loader-google";

let searchQuery = "";
let searchResults: GoogleFontResult[] = [];
let active = false;
let searchSeq = 0;

function sanitizeFamily(family: string): string {
    return family.replace(/["'\\;{}<>]/g, "").trim();
}

function fontImport(family: string, weights: string): string {
    return `@import url("https://fonts.googleapis.com/css2?family=${encodeURIComponent(family)}:wght@${weights}&display=swap");`;
}

function applyFont(family: string): void {
    const clean = sanitizeFamily(family);
    if (!clean) {
        unregisterStyle(STYLE_ID);
        return;
    }
    const codeCss = settings.store.applyOnCodeBlocks ? `--font-code: '${clean}', monospace !important;` : "";
    registerStyle(
        STYLE_ID,
        `${fontImport(clean, "300;400;500;600;700")}\n* { --font-primary: '${clean}', sans-serif !important; --font-display: '${clean}', sans-serif !important; --font-headline: '${clean}', sans-serif !important; ${codeCss} }`,
    );
}

const settings = definePluginSettings({
    selectedFont: {
        type: OptionType.STRING,
        description: "Currently selected font",
        default: "",
        hidden: true,
        onChange(value: string) {
            if (active) applyFont(value);
        },
    },
    fontSearch: {
        type: OptionType.COMPONENT,
        description: "Search and select Google Fonts",
        render(): Equicord.UiNode {
            const current = settings.store.selectedFont;
            const children: Equicord.UiNode[] = [
                { type: "heading", title: "Search Google Fonts", description: "Click on any font to apply it." },
            ];
            if (current) {
                children.push({
                    type: "row",
                    gap: 8,
                    justify: "between",
                    children: [
                        { type: "text", text: `Current font: ${current}`, weight: 600 },
                        {
                            type: "button",
                            id: "font-loader-clear",
                            label: "Reset Font",
                            icon: "icons/Refresh.svg",
                            variant: "secondary",
                            size: "small",
                            action: "clear-font",
                        },
                    ],
                });
            }
            children.push({
                type: "input",
                id: "font-loader-input",
                value: searchQuery,
                placeholder: "Search fonts...",
                action: "set-query",
            });
            if (searchResults.length > 0) {
                children.push({ type: "divider" });
                for (const font of searchResults) {
                    const cardChildren: Equicord.UiNode[] = [
                        {
                            type: "row",
                            gap: 8,
                            justify: "between",
                            children: [
                                { type: "text", text: font.displayName, weight: 600 },
                                {
                                    type: "button",
                                    id: `font-result-${font.family}`,
                                    label: current === font.family ? "Applied" : "Apply",
                                    icon: "icons/Letters.svg",
                                    variant: current === font.family ? "primary" : "secondary",
                                    size: "small",
                                    action: `select-font:${font.family}`,
                                },
                            ],
                        },
                        { type: "text", text: "The quick brown fox jumps over the lazy dog", color: "muted" },
                    ];
                    if (font.authors.length > 0) {
                        cardChildren.push({
                            type: "text",
                            text: `by ${font.authors.join(", ")}`,
                            size: 12,
                            color: "muted",
                        });
                    }
                    children.push({
                        type: "card",
                        gap: 4,
                        bordered: true,
                        children: cardChildren,
                    });
                }
            }
            return { type: "stack", gap: 8, children };
        },
        onAction(action: string, value?: string) {
            if (action === "set-query" && typeof value === "string") {
                searchQuery = value;
                const seq = ++searchSeq;
                setTimeout(() => {
                    if (!active || seq !== searchSeq) return;
                    void searchGoogleFonts(value).then(results => {
                        if (active && seq === searchSeq) searchResults = results;
                    });
                }, 300);
            } else if (action.startsWith("select-font:")) {
                const family = sanitizeFamily(action.slice("select-font:".length));
                if (!family) return;
                searchQuery = family;
                settings.store.selectedFont = family;
                applyFont(family);
            } else if (action === "clear-font") {
                searchQuery = "";
                searchResults = [];
                settings.store.selectedFont = "";
                applyFont("");
            }
        },
    },
    applyOnCodeBlocks: {
        type: OptionType.BOOLEAN,
        description: "Apply the font to code blocks",
        default: false,
        onChange() {
            if (active) applyFont(settings.store.selectedFont);
        },
    },
});

definePlugin({
    name: "FontLoader",
    description: "Loads any font from Google Fonts",
    tags: ["Appearance", "Customisation"],
    authors: [EquicordDevs.vmohammad],
    settings,

    start() {
        active = true;
        applyFont(settings.store.selectedFont);
    },

    stop() {
        active = false;
        searchSeq++;
        unregisterStyle(STYLE_ID);
        searchQuery = "";
        searchResults = [];
    },
});
