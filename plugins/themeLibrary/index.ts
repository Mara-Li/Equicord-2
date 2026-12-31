import * as DataStore from "@api/DataStore";
import { showNotification } from "@api/Notifications";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings, Settings } from "@api/Settings";
import { UserStore } from "@api/Stores";
import { copyToClipboard } from "@utils/clipboard";
import { EquicordDevs } from "@utils/constants";
import { log } from "@utils/Logger";
import { confirmAction, openModal } from "@utils/modal";
import { openExternal, showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const TOKEN_KEY = "ThemeLibrary_uniqueToken:";
const API_URL = "https://themes.equicord.org/api";
const REMOVAL_URL =
    "https://github.com/Faf4a/plugins/issues/new?labels=removal&projects=&template=request_removal.yml&title=Theme+Removal";

async function copyToken(): Promise<void> {
    const token = await DataStore.get<string>(TOKEN_KEY + UserStore.getCurrentUser()?.id);
    if (!token) {
        showToast?.("No token to copy, try authorizing first!", "critical");
        return;
    }
    copyToClipboard?.(String(token));
    showToast?.("Copied to Clipboard!", "success");
}

async function deauthorizeUser(): Promise<void> {
    const userId = UserStore.getCurrentUser()?.id;
    const token = await DataStore.get<string>(TOKEN_KEY + userId);
    if (!token) {
        showToast?.("No uniqueToken present, try authorizing first!", "critical");
        return;
    }
    const res = await fetch(API_URL + "/user/revoke", {
        method: "DELETE",
        headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${token}`,
        },
        body: JSON.stringify({ userId }),
    });
    await DataStore.del(TOKEN_KEY + userId);
    if (userId === UserStore.getCurrentUser()?.id) void loadLikes();
    if (res.ok) {
        showNotification({
            title: "ThemeLibrary",
            body: "Successfully deauthorized from ThemeLibrary!",
        });
        return;
    }
    showToast?.("Could not revoke ThemeLibrary access.", "critical");
}

function authorize() {
    const userId = UserStore.getCurrentUser()?.id;
    if (!userId) return;
    confirmAction({
        title: "Authorize ThemeLibrary",
        body: "Allow ThemeLibrary to access your Discord profile and linked accounts?",
        confirmText: "Authorize",
        async onConfirm() {
            if (userId !== UserStore.getCurrentUser()?.id) return;
            try {
                const redirect = API_URL + "/user/auth";
                const { body } = await RestAPI.post({
                    url: "/oauth2/authorize",
                    query: { client_id: "1464006702125940736", response_type: "code", redirect_uri: redirect, scope: "identify connections" },
                    body: { permissions: "0", authorize: true },
                });
                const callback = body?.location && URL.parse(body.location);
                const code = callback?.searchParams.get("code");
                if (!code || callback.origin + callback.pathname !== redirect || userId !== UserStore.getCurrentUser()?.id) throw new Error();
                const result = await fetch(redirect + "?code=" + encodeURIComponent(code), {
                    headers: { Accept: "application/json" },
                });
                if (!result.ok) throw new Error();
                const { token } = await result.json<{ token?: string }>();
                if (!token || typeof token !== "string" || userId !== UserStore.getCurrentUser()?.id) throw new Error();
                await DataStore.set(TOKEN_KEY + userId, token);
                showToast?.("ThemeLibrary authorized.", "success");
                void loadLikes();
            } catch {
                showToast?.("Could not authorize ThemeLibrary.", "critical");
            }
        },
    });
}

const settings = definePluginSettings({
    hideWarningCard: {
        type: OptionType.BOOLEAN,
        default: false,
        description: "Hide the warning card displayed at the top of the theme library tab",
        restartNeeded: false,
    },
    buttons: {
        type: OptionType.COMPONENT,
        description: "ThemeLibrary Buttons",
        render(): Equicord.UiNode {
            return {
                type: "stack",
                gap: 8,
                children: [
                    { type: "heading", title: "ThemeLibrary Auth" },
                    {
                        type: "row",
                        gap: 8,
                        wrap: true,
                        children: [
                            { type: "button", id: "tl-auth", label: "Authorize with ThemeLibrary", action: "authorize" },
                            { type: "button", id: "tl-copy", label: "Copy ThemeLibrary Token", action: "copy-token" },
                            { type: "button", id: "tl-deauth", label: "Deauthorize ThemeLibrary", variant: "danger", action: "deauth" },
                        ],
                    },
                    { type: "heading", title: "Theme Removal" },
                    { type: "text", text: "All Theme Authors are given credit in the theme info, no source has been modified, if you wish your theme to be removed anyway, open an Issue by clicking below." },
                    { type: "button", id: "tl-removal", label: "Request Theme Removal", icon: "icons/LinkExternalSmall.svg", action: "request-removal" },
                ],
            };
        },
        onAction(action: string) {
            if (action === "authorize") authorize();
            else if (action === "copy-token") void copyToken();
            else if (action === "deauth") void deauthorizeUser().catch(e => log.error("Failed to deauthorize", e));
            else if (action === "request-removal") openExternal?.(REMOVAL_URL);
        },
    },
});

interface Theme {
    name: string;
    content?: string;
    description: string;
    release_date: string;
    version?: string;
    type?: string;
    tags?: string[];
    thumbnail_url?: string;
    likes?: number;
    author?: { discord_name: string; } | { discord_name: string; }[];
    id?: string;
    requiresThemeAttributes?: boolean;
}

const filters = ["All", "Theme", "Snippet", "Dark", "Light", "Most Liked", "Installed", "Not Installed"];
const pageSize = 12;
let themes: Theme[] | undefined;
let search = "";
let filter = "All";
let page = 0;
let status = "";
let revision = 0;
let viewer: string | undefined;
const pending = new Set<string>();
const likes = new Map<string, { likes: number; hasLiked?: boolean; }>();

async function loadLikes() {
    const request = ++revision;
    const userId = UserStore.getCurrentUser()?.id;
    try {
        const token = await DataStore.get<string>(TOKEN_KEY + userId);
        const response = await fetch(API_URL + "/likes/get", {
            headers: token ? { Authorization: `Bearer ${token}` } : {},
        });
        if (!response.ok) return;
        const data = await response.json<{ likes: { themeId: number; likes: number; hasLiked?: boolean; }[] }>();
        if (request !== revision || userId !== UserStore.getCurrentUser()?.id || !Array.isArray(data.likes)) return;
        likes.clear();
        for (const row of data.likes) likes.set(String(row.themeId), row);
        equicord.refreshSettingsTab();
    } catch {
        log.error("Could not load theme likes");
    }
}

function themeLink(theme: Theme) {
    return theme.id && theme.id !== "preview" && /^[\w-]+$/.test(theme.id) ? `${API_URL}/${theme.id}` : "";
}

function authors(theme: Theme) {
    return (Array.isArray(theme.author) ? theme.author : [theme.author]).map(author => author?.discord_name).filter(Boolean).join(", ");
}

function toggleTheme(link: string) {
    const links: string[] = Settings.themeLinks ?? [];
    if (links.includes(link)) {
        const enabled: string[] = Settings.enabledThemeLinks ?? [];
        if (enabled.includes(link)) Settings.enabledThemeLinks = enabled.filter(url => url !== link);
        Settings.themeLinks = links.filter(url => url !== link);
    } else {
        Settings.themeLinks = [...links, link];
    }
}

definePlugin({
    name: "ThemeLibrary",
    description: "A library of themes for Vencord.",
    tags: ["Appearance", "Customisation"],
    authors: [EquicordDevs.Fafa],
    settings,
    toolboxActions: {
        "Open Theme Library": () => equicord.openSettingsTab(),
    },
    settingsTab: {
        render() {
            const userId = UserStore.getCurrentUser()?.id;
            if (viewer !== userId || (!themes && !status)) {
                viewer = userId;
                likes.clear();
                void loadLikes();
            }
            if (!themes && !status) {
                status = "Loading themes...";
                fetch(API_URL + "/themes").then(async response => {
                    if (!response.ok) throw new Error(String(response.status));
                    themes = Object.values(await response.json() as Record<string, Theme>)
                        .filter(theme => typeof theme?.name === "string" && typeof theme.description === "string")
                        .sort((a, b) => Date.parse(b.release_date) - Date.parse(a.release_date));
                }).catch(() => {
                    status = "Could not fetch the theme list. Try again later.";
                }).finally(() => equicord.refreshSettingsTab());
            }
            const children: Equicord.UiNode[] = [{ type: "heading", title: "Theme Library" }];
            if (!settings.store.hideWarningCard) {
                children.push({
                    type: "card",
                    children: [
                        { type: "heading", title: "Want your theme removed?" },
                        { type: "button", id: "tl-issue", label: "GitHub", action: "request-removal" },
                        { type: "button", id: "tl-hide", label: "Hide", variant: "danger", action: "hide" },
                    ],
                });
            }
            if (!themes) {
                children.push({ type: "text", text: status });
                if (status !== "Loading themes...") children.push({ type: "button", id: "tl-retry", label: "Retry", action: "retry" });
                return { type: "stack", gap: 12, children };
            }

            const installed = new Set<string>(Settings.themeLinks ?? []);
            const query = search.trim().toLowerCase();
            const results = themes.filter(theme => {
                const tags = Array.isArray(theme.tags) ? theme.tags.map(tag => String(tag).toLowerCase()) : [];
                if (query && !tags.includes(query) && ![theme.name, theme.description, authors(theme)].some(text => text.toLowerCase().includes(query))) return false;
                if (filter === "Installed" || filter === "Not Installed") return installed.has(themeLink(theme)) === (filter === "Installed");
                return filter === "All" || filter === "Most Liked" || tags.includes(filter.toLowerCase()) || theme.type?.toLowerCase() === filter.toLowerCase();
            });
            if (filter === "Most Liked") results.sort((a, b) => (b.likes ?? 0) - (a.likes ?? 0));
            const pages = Math.max(1, Math.ceil(results.length / pageSize));
            page = Math.min(page, pages - 1);
            children.push({
                type: "row", gap: 8, children: [
                    { type: "input", id: "tl-search", placeholder: "Search themes", value: search, action: "search" },
                    { type: "select", id: "tl-filter", action: "filter", value: filter, options: filters.map(label => ({ label, value: label })) },
                ],
            });
            if (!results.length) children.push({ type: "text", text: "No matching themes" });
            for (const theme of results.slice(page * pageSize, (page + 1) * pageSize)) {
                const index = themes.indexOf(theme);
                const link = themeLink(theme);
                const added = installed.has(link);
                const disabled = !link || !theme.content;
                const vote = likes.get(String(theme.id));
                const card: Equicord.UiNode[] = [{ type: "heading", title: theme.name }];
                if (theme.thumbnail_url?.startsWith("https://")) card.push({ type: "image", src: theme.thumbnail_url, width: 320, height: 160, radius: 6 });
                card.push(
                    { type: "text", text: theme.description },
                    { type: "row", gap: 8, children: [
                        { type: "button", id: "tl-toggle-" + index, action: "toggle:" + index, label: added ? "Remove Theme" : "Add Theme", variant: added ? "danger" : "positive", disabled },
                        { type: "button", id: "tl-info-" + index, action: "info:" + index, label: "Theme Info" },
                        { type: "button", id: "tl-like-" + index, action: "like:" + index, label: `${vote?.hasLiked ? "Unlike" : "Like"} (${vote?.likes ?? theme.likes ?? 0})`, disabled: !link || pending.has(String(theme.id)) },
                        { type: "button", id: "tl-source-" + index, action: "source:" + index, label: "View Source", disabled },
                    ] },
                );
                children.push({ type: "card", gap: 6, children: card });
            }
            if (pages > 1) children.push({
                type: "row", gap: 8, children: [
                    { type: "button", id: "tl-prev", action: "prev", label: "Previous", disabled: page === 0 },
                    { type: "text", text: `${page + 1} / ${pages}` },
                    { type: "button", id: "tl-next", action: "next", label: "Next", disabled: page + 1 >= pages },
                ],
            });
            return { type: "stack", gap: 12, children };
        },
        async onAction(action, value) {
            if (action === "hide") settings.store.hideWarningCard = true;
            else if (action === "request-removal") openExternal?.(REMOVAL_URL);
            else if (action === "retry") status = "";
            else if (action === "next") page++;
            else if (action === "prev") page = Math.max(0, page - 1);
            else if (action === "search" || action === "filter") {
                page = 0;
                if (action === "search") search = value ?? "";
                else filter = value && filters.includes(value) ? value : "All";
            } else {
                const [kind, index] = action.split(":");
                const theme = themes?.[Number(index)];
                if (!theme) return;
                const link = themeLink(theme);
                if (kind === "info") {
                    const details = [
                        authors(theme), theme.description, theme.version && "Version " + theme.version,
                        theme.release_date?.slice(0, 10), theme.tags?.join(", "),
                        theme.requiresThemeAttributes && "Requires ThemeAttributes",
                    ].filter(Boolean);
                    openModal({ title: theme.name, body: { type: "text", text: details.join("\n\n") } });
                } else if (kind === "like" && link) {
                    const id = String(theme.id);
                    if (pending.has(id)) return;
                    pending.add(id);
                    const userId = UserStore.getCurrentUser()?.id;
                    const vote = likes.get(id);
                    try {
                        const token = await DataStore.get<string>(TOKEN_KEY + userId);
                        if (!userId || userId !== UserStore.getCurrentUser()?.id) return;
                        if (!token) return authorize();
                        const remove = vote?.hasLiked;
                        likes.set(id, { likes: (vote?.likes ?? theme.likes ?? 0) + (remove ? -1 : 1), hasLiked: !remove });
                        equicord.refreshSettingsTab();
                        const response = await fetch(API_URL + (remove ? "/likes/remove" : "/likes/add"), {
                            method: "POST",
                            headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
                            body: JSON.stringify({ themeId: theme.id }),
                        });
                        if (!response.ok) throw new Error();
                        await loadLikes();
                    } catch {
                        if (userId !== UserStore.getCurrentUser()?.id) return;
                        if (vote) likes.set(id, vote);
                        else likes.delete(id);
                        showToast?.("Could not update theme like.", "critical");
                    } finally {
                        pending.delete(id);
                        equicord.refreshSettingsTab();
                    }
                } else if (kind === "source" && link && theme.content) {
                    let source: string | undefined;
                    try {
                        const header = atob(theme.content).match(/\/\*\*[\s\S]*?\*\//)?.[0];
                        source = header?.match(/@source[ \t]+([^\s*]+)/)?.[1];
                    } catch {
                        source = undefined;
                    }
                    const url = source && URL.parse(source);
                    openExternal?.(url && /^https?:$/.test(url.protocol) && !url.username && !url.password ? url.href : link);
                } else if (kind === "toggle" && link && theme.content) {
                    if (theme.requiresThemeAttributes && !Settings.plugins.ThemeAttributes?.enabled) {
                        confirmAction({
                            title: "Hold on!",
                            body: "This theme requires the ThemeAttributes plugin to work properly! Do you want to enable it?",
                            confirmText: "Enable Plugin",
                            onConfirm() {
                                Settings.plugins.ThemeAttributes ??= {};
                                Settings.plugins.ThemeAttributes.enabled = true;
                                toggleTheme(link);
                                equicord.refreshSettingsTab();
                            },
                        });
                    } else {
                        toggleTheme(link);
                    }
                }
            }
        },
    },
});
