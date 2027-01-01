import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { copyToClipboard } from "@utils/clipboard";
import { Devs } from "@utils/constants";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

type ThemeColors = [primary: number, accent: number];

const DECODE_RE = /\[#([a-fA-F0-9]{1,6}),#([a-fA-F0-9]{1,6})\]/;
const profileCache = new Map<string, ReturnType<typeof profileTheme>>();

function encode([primary, accent]: ThemeColors): string {
    const message = `[#${primary.toString(16).padStart(6, "0")},#${accent.toString(16).padStart(6, "0")}]`;
    const encoded = Array.from(message)
        .map(x => x.codePointAt(0)!)
        .filter(x => x >= 0x20 && x <= 0x7f)
        .map(x => String.fromCodePoint(x + 0xe0000))
        .join("");
    return " " + encoded;
}

function decode(bio: string | null | undefined): ThemeColors | null {
    if (!bio) return null;
    let ascii = "";
    for (const ch of bio) {
        const cp = ch.codePointAt(0)!;
        if (cp >= 0xe0000 && cp <= 0xe007f) {
            ascii += String.fromCodePoint(cp - 0xe0000);
        }
    }
    const match = ascii.match(DECODE_RE);
    if (!match) return null;
    return [parseInt(match[1], 16), parseInt(match[2], 16)];
}

function toHex(color: number): string {
    return `#${(color & 0xffffff).toString(16).padStart(6, "0")}`;
}

function foreground(rgb: number): string {
    const brightness = 299 * (rgb >> 16) + 587 * (rgb >> 8 & 255) + 114 * (rgb & 255);
    return brightness >= 127500 ? "#000000" : "#ffffff";
}

function parseHex(value: string): number | null {
    const hex = value.trim().replace(/^#/, "");
    if (!/^[0-9a-f]{6}$/i.test(hex)) return null;
    return parseInt(hex, 16);
}

function profileTheme(profile: Record<string, any>, guildId?: string) {
    const member = guildId ? profile.guild_member_profile : null;
    const user = profile.user_profile;
    const themeColors = decode(member?.bio) ?? decode(user?.bio);
    const hasNitroColors = [member, user].some(p => Array.isArray(p?.theme_colors) && p.theme_colors.length >= 2);
    return { themeColors, hasNitroColors };
}

function resolveCachedProfile(userId: string, guildId?: string) {
    const key = guildId ? `${userId}:${guildId}` : userId;
    const profile = equicord.stores.profile(userId, guildId);
    if (profile) profileCache.set(key, profileTheme(profile, guildId));
    return profileCache.get(key);
}

function applyDecodedToUser(user: Record<string, any> | undefined): boolean {
    if (!user || typeof user !== "object" || typeof user.bio !== "string") return false;
    if (settings.store.nitroFirst && Array.isArray(user.theme_colors) && user.theme_colors.length >= 2) return false;
    const decoded = decode(user.bio);
    if (!decoded) return false;
    user.theme_colors = decoded;
    return true;
}

const settings = definePluginSettings({
    nitroFirst: {
        description: "Default color source if both are present",
        type: OptionType.SELECT,
        options: [
            { label: "Nitro colors", value: true, default: true },
            { label: "Fake colors", value: false },
        ],
    },
});

let primaryColor = 0;
let accentColor = 0;
let loadedSelf = false;
let previewBio: string | undefined;
let pickerRevision = 0;

async function loadSelfColors(refresh: boolean): Promise<void> {
    if (loadedSelf && !refresh) return;
    const me = UserStore.getCurrentUser();
    if (!me?.id) return;
    loadedSelf = true;
    const cached = refresh ? null : equicord.stores.profile(me.id);
    if (cached) {
        previewBio = cached.user_profile?.bio;
        const { themeColors } = profileTheme(cached);
        if (themeColors) [primaryColor, accentColor] = themeColors;
        return;
    }
    const revision = ++pickerRevision;
    try {
        const res = await RestAPI.get<Record<string, any>>({ url: `/users/${me.id}/profile` });
        if (revision !== pickerRevision || UserStore.getCurrentUser()?.id !== me.id) return;
        previewBio = res.body.user_profile?.bio;
        const entry = profileTheme(res.body);
        profileCache.set(me.id, entry);
        if (entry.themeColors) [primaryColor, accentColor] = entry.themeColors;
        equicord.refreshSettingsTab();
        if (refresh) {
            if (entry.themeColors) showToast?.("Loaded 3y3 colors from your bio.", "success");
            else showToast?.("No 3y3 theme colors found in your bio.", "info");
        }
    } catch {
        if (refresh && revision === pickerRevision) showToast?.("Could not load your profile.", "critical");
    }
}

definePlugin({
    name: "FakeProfileThemes",
    description: "Allows profile theming by hiding the colors in your bio thanks to invisible 3y3 encoding",
    tags: ["Appearance", "Customisation"],
    authors: [Devs.Alyxia, Devs.Remty],
    isVencord: true,
    settings,

    settingsAboutComponent() {
        void loadSelfColors(false);
        const me = UserStore.getCurrentUser();
        const name = me?.global_name || me?.username || "";
        const bio = String(previewBio ?? me?.bio ?? "").replace(/[\u{e0020}-\u{e007e}]+/gu, "").trim();
        const avatar = me?.avatar && `https://cdn.discordapp.com/avatars/${me.id}/${me.avatar}.${me.avatar.startsWith("a_") ? "gif" : "png"}?size=128`;
        return {
            type: "stack",
            gap: 8,
            children: [
                { type: "heading", title: "Usage" },
                {
                    type: "text",
                    text: "Pick Primary and Accent colors below, click Copy 3y3, and paste the invisible text anywhere in your Discord bio.",
                    color: "muted",
                },
                { type: "divider" },
                { type: "heading", title: "Color Pickers" },
                {
                    type: "row",
                    gap: 12,
                    align: "center",
                    children: [
                        { type: "color", id: "fpt-primary", value: toHex(primaryColor), placeholder: "#000000", action: "primary" },
                        { type: "color", id: "fpt-accent", value: toHex(accentColor), placeholder: "#000000", action: "accent" },
                    ],
                },
                {
                    type: "row",
                    gap: 8,
                    align: "center",
                    children: [
                        { type: "badge", text: `Primary ${toHex(primaryColor)}`, bg: toHex(primaryColor), color: foreground(primaryColor) },
                        { type: "badge", text: `Accent ${toHex(accentColor)}`, bg: toHex(accentColor), color: foreground(accentColor) },
                    ],
                },
                {
                    type: "row",
                    gap: 8,
                    children: [
                        { type: "button", id: "fpt-copy", label: "Copy 3y3", icon: "icons/Copy.svg", variant: "primary", action: "copy" },
                        { type: "button", id: "fpt-load", label: "Load From My Bio", icon: "icons/Refresh.svg", variant: "secondary", action: "load" },
                    ],
                },
                { type: "heading", title: "Preview" },
                {
                    type: "card",
                    background: toHex(primaryColor),
                    bordered: false,
                    gap: 12,
                    children: [
                        {
                            type: "row",
                            gap: 12,
                            children: [
                                { type: "avatar", userId: me?.id, name, src: avatar, size: 64 },
                                {
                                    type: "stack",
                                    gap: 2,
                                    children: [
                                        { type: "text", text: name, size: 18, weight: 600, color: foreground(primaryColor) },
                                        { type: "text", text: me?.username ?? "", color: foreground(primaryColor) },
                                    ],
                                },
                            ],
                        },
                        {
                            type: "card",
                            bordered: false,
                            background: toHex(accentColor),
                            children: bio ? [{ type: "text", text: bio, color: foreground(accentColor) }] : [],
                        },
                    ],
                },
            ],
        };
    },

    onAboutAction(action, value) {
        if (action === "primary" && typeof value === "string") {
            const parsed = parseHex(value);
            if (parsed !== null) {
                primaryColor = parsed;
                pickerRevision++;
                loadedSelf = true;
                equicord.refreshSettingsTab();
            }
        } else if (action === "accent" && typeof value === "string") {
            const parsed = parseHex(value);
            if (parsed !== null) {
                accentColor = parsed;
                pickerRevision++;
                loadedSelf = true;
                equicord.refreshSettingsTab();
            }
        } else if (action === "copy") {
            if (copyToClipboard?.(encode([primaryColor, accentColor]))) {
                showToast?.("Copied 3y3 to clipboard!", "success");
            }
        } else if (action === "load") {
            void loadSelfColors(true);
        }
    },

    renderProfileSection: {
        async render({ userId }) {
            const channelId = SelectedChannelStore.getChannelId();
            const guildId = channelId ? ChannelStore.getChannel(channelId)?.guild_id : undefined;
            let entry = resolveCachedProfile(userId, guildId);
            if (!entry) {
                try {
                    const res = await RestAPI.get<Record<string, any>>({
                        url: `/users/${userId}/profile`,
                        query: guildId ? { guild_id: guildId } : undefined,
                    });
                    entry = profileTheme(res.body, guildId);
                    profileCache.set(guildId ? `${userId}:${guildId}` : userId, entry);
                } catch {
                    return null;
                }
            }
            if (!entry.themeColors) return null;
            if (settings.store.nitroFirst && entry.hasNitroColors) return null;
            const [primary, accent] = entry.themeColors;
            return {
                type: "card",
                gap: 6,
                padding: 8,
                bordered: true,
                children: [
                    { type: "text", text: "Fake Profile Theme (3y3)", size: 12, weight: 600 },
                    {
                        type: "row",
                        gap: 6,
                        wrap: true,
                        align: "center",
                        children: [
                            { type: "dot", color: toHex(primary), size: 12 },
                            { type: "text", text: toHex(primary), size: 12 },
                            { type: "dot", color: toHex(accent), size: 12 },
                            { type: "text", text: toHex(accent), size: 12 },
                            { type: "button", id: `fpt-copy-${userId}`, label: "Copy 3y3", variant: "secondary", size: "small", action: `copy:${toHex(primary)}:${toHex(accent)}` },
                        ],
                    },
                ],
            };
        },
    },

    gateway: {
        "equicord:extension-click"({ owner, slot, action }: Equicord.UiClickEvent) {
            if (owner !== "FakeProfileThemes" || slot !== "profile_section" || !action?.startsWith("copy:")) return;
            const [, primary, accent] = action.split(":");
            const first = parseHex(primary ?? "");
            const second = parseHex(accent ?? "");
            if (first !== null && second !== null && copyToClipboard?.(encode([first, second]))) {
                showToast?.("Copied 3y3 to clipboard!", "success");
            }
        },
    },

    gatewayBefore: {
        READY(data: Record<string, any>) {
            pickerRevision++;
            profileCache.clear();
            loadedSelf = false;
            previewBio = undefined;
            primaryColor = 0;
            accentColor = 0;
            let changed = applyDecodedToUser(data?.user);
            if (Array.isArray(data?.users)) {
                for (const u of data.users) {
                    if (applyDecodedToUser(u)) changed = true;
                }
            }
            if (changed) return data;
        },
        USER_UPDATE(data: Record<string, any>) {
            if (applyDecodedToUser(data)) return data;
        },
    },

    stop() {
        pickerRevision++;
        profileCache.clear();
        loadedSelf = false;
        previewBio = undefined;
        primaryColor = 0;
        accentColor = 0;
    },
});
