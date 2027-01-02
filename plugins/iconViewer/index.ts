import { saveBytes } from "@api/Files";
import { exportIcon } from "@api/Images";
import { colorTokens } from "@api/Styles";
import { copyToClipboard } from "@utils/clipboard";
import { Devs } from "@utils/constants";
import { log } from "@utils/Logger";
import { openModal } from "@utils/modal";
import { searchIconSource, showToast } from "@utils/native";
import definePlugin from "@utils/types";

const formats = ["png", "svg", "jpeg", "webp", "gif", "avif"] as const;

let search = "";
let bySource = false;

definePlugin({
    name: "IconViewer",
    description: "Adds a new tab to settings to preview all icons.",
    tags: ["Developers"],
    authors: [Devs.iamme],
    settingsAboutComponent() {
        return {
            type: "stack", gap: 6, children: [
                { type: "heading", title: "Features" },
                { type: "text", text: "Preview, copy and save icons in different colors." },
                { type: "heading", title: "Special thanks" },
                { type: "text", text: "krystalskullofficial._.\ndavr1\nsuffocate" },
            ],
        };
    },
    toolboxActions: {
        "Open Icons Tab": () => equicord.openSettingsTab(),
    },
    settingsTab: {
        render() {
            const icons = equicord.iconNames();
            const query = search.toLowerCase().trim();
            const words = query.split(/\s+/);
            const source = bySource && search ? searchIconSource?.(search) : undefined;
            const paths = new Set(source);
            const matches = icons.filter(icon => {
                if (bySource) return !search || paths.has(icon);
                const name = icon.replace(/^icons\//, "").replace(/\.svg$/, "");
                const parts = name.replace(/([A-Z][a-z]*)/g, " $1").toLowerCase().split(" ");
                return name.toLowerCase().includes(query) || words.every(word => parts.includes(word));
            });
            return {
                type: "stack", gap: 16, children: [
                    { type: "input", id: "icon-search", label: "Search icons", autoFocus: true, placeholder: "Search " + icons.length + " icons...", value: search, action: "search" },
                    { type: "switch", id: "icon-source", label: "Search SVG source", value: bySource, action: "source" },
                    bySource && search && !source
                        ? { type: "text", text: "Icon sources are unavailable." }
                        : { type: "icon_grid", icons: matches },
                ],
            };
        },
        onAction(action, value) {
            if (action === "search") search = value ?? "";
            else if (action === "source") bySource = value === "true";
            else if (equicord.iconNames().includes(action)) {
                const name = action.replace(/^icons\//, "").replace(/\.svg$/, "");
                const tokens = colorTokens().map(token => "theme:" + token);
                const colors = ["default", "muted", "brand", "positive", "danger", "warning", "surface", "active", "link", ...tokens];
                let color = colors[0];
                let filter = "";
                let format: typeof formats[number] = "png";
                let saving = false;
                function body(): Equicord.UiNode {
                    const matches = colors.filter(key => key.replace(/^theme:/, "").includes(filter.toLowerCase().replace(/[ _]/g, "-")));
                    if (!matches.includes(color)) matches.unshift(color);
                    return {
                        type: "stack", gap: 16, children: [
                            {
                                type: "row", gap: 12, align: "center", justify: "center",
                                children: [64, 12, 16, 20, 24, 32].map(size => ({ type: "icon", icon: action, size, color })),
                            },
                            {
                                type: "select", id: "icon-palette", value: color, action: "color",
                                options: matches.map(value => ({ label: value.replace(/^theme:/, "--"), value })),
                            },
                            {
                                type: "row", gap: 8, align: "center", children: [
                                    { type: "button", id: "prev", label: "Previous", action: "prev" },
                                    { type: "color", id: "preview-color", value: color, action: "color" },
                                    { type: "button", id: "next", label: "Next", action: "next" },
                                    { type: "button", id: "copy-code", label: "Copy Code", action: "copy-code" },
                                ],
                            },
                            ...tokens.length ? [{ type: "input" as const, id: "color-search", value: filter, placeholder: "Search colors", action: "filter" }] : [],
                            {
                                type: "row", gap: 8, align: "center", children: [
                                    {
                                        type: "select", id: "icon-format", value: format, action: "format", grow: true,
                                        options: formats.map(value => ({ label: value.toUpperCase(), value })),
                                    },
                                    { type: "button", id: "save-icon", label: "Save As", action: "save", colorValue: color, disabled: saving },
                                    { type: "button", id: "log-icon", label: "Log SVG", action: "log", colorValue: color, disabled: saving },
                                ],
                            },
                        ],
                    };
                }
                const modal = openModal({
                    title: name,
                    size: "md",
                    body: body(),
                    footer: [
                        { label: "Copy Name", action: "copy-name" },
                        { label: "Copy Path", action: "copy-path" },
                        { label: "Copy Color", action: "copy-color" },
                    ],
                    async onAction(key, value) {
                        if (key === "save" || key === "log") {
                            if (saving || !value || !/^[0-9a-f]{8}$/i.test(value)) return;
                            const rgba = parseInt(value, 16);
                            const filename = `${name}-${color.replace(/^(theme:|#)/, "").replace(/[^\w-]/g, "_")}-32px.${format}`;
                            saving = true;
                            modal.update({ body: body() });
                            try {
                                if (key === "log") log.info(name, new TextDecoder().decode(await exportIcon(action, rgba, "svg")));
                                else await saveBytes(filename, await exportIcon(action, rgba, format));
                            } catch (error) {
                                showToast?.(String(error), "danger");
                            } finally {
                                saving = false;
                                modal.update({ body: body() });
                            }
                            return;
                        }
                        if (key === "format") format = formats.find(option => option === value) ?? format;
                        else if (key === "filter") filter = value ?? "";
                        else if (key === "color") color = value ?? "";
                        else if (key === "prev" || key === "next") {
                            const index = colors.indexOf(color);
                            color = key === "next" ? colors[(index + 1) % colors.length] : colors[index > 0 ? index - 1 : colors.length - 1];
                        } else {
                            let text: string;
                            if (key === "copy-name") text = name;
                            else if (key === "copy-path") text = action;
                            else if (key === "copy-color") text = color.startsWith("theme:") ? `var(--${color.slice(6)})` : color;
                            else if (key === "copy-code") {
                                text = `const icon: Equicord.UiNode = { type: "icon", icon: ${JSON.stringify(action)}, size: 16, color: ${JSON.stringify(color)} };`;
                            } else return;
                            if (text && copyToClipboard?.(text)) showToast?.("Copied", "success");
                            return;
                        }
                        modal.update({ body: body() });
                    },
                });
            }
        },
    },
});
