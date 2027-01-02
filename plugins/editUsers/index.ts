import { NavContextMenuPatchCallback } from "@api/ContextMenu";
import * as DataStore from "@api/DataStore";
import { pickFiles } from "@api/Files";
import { thumbnail } from "@api/Images";
import { refreshMemberListDecorators } from "@api/MemberListDecorators";
import { refreshMessageDecorations } from "@api/MessageDecorations";
import { updateMessage } from "@api/MessageUpdater";
import { RestAPI } from "@api/RestAPI";
import { definePluginSettings } from "@api/Settings";
import { ChannelStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { avatarUrlFor, defaultAvatarIndex } from "@utils/mentionAccessory";
import { openModal } from "@utils/modal";
import { setEditUserBanners, setEditUserColors, showToast } from "@utils/native";
import definePlugin from "@utils/types";

const enum OverrideFlags {
    None = 0,
    PreferServerNicks = 1 << 0,
    DisableNicks = 1 << 1,
    KeepServerAvatar = 1 << 2,
    DisableServerAvatars = 1 << 3,
    KeepServerBanner = 1 << 4,
    DisableServerBanners = 1 << 5,
    OverrideRoleColor = 1 << 6,
    UseDefaultAvatar = 1 << 7,
}

const enum CosmeticType {
    AvatarDecoration = 0,
    ProfileEffect = 1,
    Nameplate = 2,
    ProfileFrame = 3,
}

type UserTag = "" | "BOT" | "OFFICIAL" | "SERVER" | "ORIGINAL_POSTER" | "NONE";

interface CosmeticOverride {
    skuId: string;
    name?: string;
    asset?: string;
    label?: string;
    palette?: string;
}

type LocalImages = Partial<Record<"avatar" | "banner", string>>;
const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
const IMAGE_KEY = "edit-users-images";
let localImages: Record<string, LocalImages> = {};

interface UserOverride {
    username: string;
    usernameColor: string;
    avatarUrl: string;
    bannerUrl: string;
    bannerColor: string;
    pronouns: string;
    decoration: string | CosmeticOverride;
    profileEffect: string | CosmeticOverride;
    nameplate: string | CosmeticOverride;
    profileFrame: string | CosmeticOverride;
    tag: UserTag;
    flags: OverrideFlags;
}

const TABS = [
    { id: "name", label: "Display Name" },
    { id: "avatar", label: "Avatar" },
    { id: "banner", label: "Banner" },
    { id: "profile", label: "Profile" },
] as const;

type Tab = typeof TABS[number]["id"];

const COSMETIC_TYPES = [
    { key: "decoration", label: "Avatar Decoration", type: CosmeticType.AvatarDecoration },
    { key: "profileEffect", label: "Profile Effect", type: CosmeticType.ProfileEffect },
    { key: "nameplate", label: "Nameplate", type: CosmeticType.Nameplate },
    { key: "profileFrame", label: "Profile Frame", type: CosmeticType.ProfileFrame },
] as const;

type CosmeticKey = typeof COSMETIC_TYPES[number]["key"];

const GUILD_OPTIONS = {
    name: [OverrideFlags.DisableNicks, OverrideFlags.PreferServerNicks, "nicknames"],
    avatar: [OverrideFlags.DisableServerAvatars, OverrideFlags.KeepServerAvatar, "avatars"],
    banner: [OverrideFlags.DisableServerBanners, OverrideFlags.KeepServerBanner, "banners"],
} as const;

const TAG_OPTIONS: readonly { label: string; value: UserTag; }[] = [
    { label: "Default", value: "" },
    { label: "App", value: "BOT" },
    { label: "Official", value: "OFFICIAL" },
    { label: "Server", value: "SERVER" },
    { label: "Original Poster", value: "ORIGINAL_POSTER" },
    { label: "Hide tag", value: "NONE" },
];

const SNOWFLAKE_RE = /^\d{17,20}$/;

const emptyOverride: UserOverride = Object.freeze({
    username: "",
    usernameColor: "",
    avatarUrl: "",
    bannerUrl: "",
    bannerColor: "",
    pronouns: "",
    decoration: "",
    profileEffect: "",
    nameplate: "",
    profileFrame: "",
    tag: "",
    flags: OverrideFlags.None,
});

function hasFlag(flags: OverrideFlags | undefined, flag: OverrideFlags): boolean {
    return Boolean((flags ?? 0) & flag);
}

function getShopSku(input: string): string | undefined {
    const trimmed = input.trim();
    if (SNOWFLAKE_RE.test(trimmed)) return trimmed;
    try {
        const url = new URL(trimmed);
        const isDiscordShop = url.protocol === "https:"
            && /^(?:(?:canary|ptb|www)\.)?discord\.com$/.test(url.hostname)
            && url.pathname === "/shop";
        if (isDiscordShop) {
            return /^#itemSkuId=(\d{17,20})$/.exec(url.hash)?.[1];
        }
    } catch {
        return undefined;
    }
    return undefined;
}

async function prepareImage(input: Uint8Array, kind: keyof LocalImages): Promise<string> {
    if (!input.length || input.length > MAX_IMAGE_BYTES) throw new Error("Invalid image size.");
    const bytes = await thumbnail(input, kind === "avatar" ? 256 : 512);
    return `data:image/webp;base64,${bytes.toBase64()}`;
}

function avatarOverride(userId: string, override: Partial<UserOverride>, local?: string): string | undefined {
    if (hasFlag(override.flags, OverrideFlags.UseDefaultAvatar))
        return `https://cdn.discordapp.com/embed/avatars/${defaultAvatarIndex(userId)}.png`;
    if (local) return local;
    const url = typeof override.avatarUrl === "string" ? override.avatarUrl.trim() : "";
    return url.startsWith("https://") ? url : undefined;
}

function getDecorationPreviewUrl(decoration: UserOverride["decoration"] | undefined): string | undefined {
    if (!decoration) return undefined;
    const asset = typeof decoration === "string" ? decoration : decoration.asset;
    if (!asset) return undefined;
    return `https://cdn.discordapp.com/avatar-decoration-presets/${encodeURIComponent(asset)}.png?size=64&passthrough=true`;
}

function isEquipped(item: any): boolean {
    return item != null && (!item.expires_at || Date.parse(item.expires_at) > Date.now());
}

function readProfileCosmetics(profile: any, user: any): Partial<Pick<UserOverride, CosmeticKey>> {
    const out: Partial<Pick<UserOverride, CosmeticKey>> = {};
    for (const { key, type } of COSMETIC_TYPES) {
        const item = Array.isArray(profile?.collectibles)
            ? profile.collectibles.find((c: any) => c?.type === type && isEquipped(c))
            : undefined;
        const equipped = key === "decoration"
            ? user?.avatar_decoration_data
            : key === "nameplate" ? user?.collectibles?.nameplate : undefined;
        const metadata = isEquipped(equipped) ? equipped : undefined;
        const legacyEffect = key === "profileEffect" && isEquipped(profile?.profile_effect)
            ? profile.profile_effect
            : undefined;
        const skuId = item?.sku_id ?? metadata?.sku_id ?? legacyEffect?.sku_id ?? legacyEffect?.id;
        if (skuId) {
            const details = metadata?.sku_id === skuId ? metadata : item;
            out[key] = {
                skuId: String(skuId),
                asset: details?.asset,
                label: details?.label,
                palette: details?.palette,
            };
        } else if (key === "decoration" && metadata?.asset) {
            out.decoration = String(metadata.asset);
        }
    }
    return out;
}

async function fetchShopProduct(skuId: string): Promise<{ name?: string; items: any[]; } | undefined> {
    const res = await RestAPI.get<Record<string, any>>({
        url: `/collectibles-products/${skuId}`,
        query: { include_bundles: true },
    });
    const body = res.body;
    if (!body || typeof body !== "object") return undefined;
    const items = Array.isArray(body.items) ? body.items : Array.isArray(body.bundled_products)
        ? body.bundled_products.flatMap((p: any) => Array.isArray(p?.items) ? p.items : [])
        : [];
    return { name: typeof body.name === "string" ? body.name : undefined, items };
}

async function fetchProfileCosmetics(userId: string): Promise<Partial<Pick<UserOverride, CosmeticKey>>> {
    const channelId = SelectedChannelStore.getChannelId();
    const guildId = channelId ? ChannelStore.getChannel(channelId)?.guild_id : undefined;
    let body: Record<string, any> | undefined;
    try {
        const res = await RestAPI.get<Record<string, any>>({
            url: `/users/${userId}/profile`,
            query: guildId ? { guild_id: guildId } : undefined,
        });
        body = res.body;
    } catch (error: any) {
        if (!guildId || (error?.status !== 403 && error?.status !== 404)) throw error;
        const res = await RestAPI.get<Record<string, any>>({ url: `/users/${userId}/profile` });
        body = res.body;
    }
    const cosmetics: Partial<Pick<UserOverride, CosmeticKey>> = {
        ...readProfileCosmetics(body?.user_profile, body?.user),
        ...readProfileCosmetics(body?.guild_member_profile, body?.guild_member),
    };
    const nameplate = cosmetics.nameplate;
    if (typeof nameplate === "object" && nameplate && !nameplate.asset && nameplate.skuId) {
        try {
            const product = await fetchShopProduct(nameplate.skuId);
            const item = product?.items.find((entry: any) =>
                entry?.type === CosmeticType.Nameplate && String(entry?.sku_id ?? entry?.skuId) === nameplate.skuId
            );
            if (item?.asset) {
                cosmetics.nameplate = {
                    skuId: nameplate.skuId,
                    name: product?.name,
                    asset: item.asset,
                    label: item.label,
                    palette: item.palette,
                };
            }
        } catch {
            // Keep SKU-only nameplate if the shop product lookup fails.
        }
    }
    return cosmetics;
}

function getEffectiveName(userId: string | undefined, nickname?: string | null): string | undefined {
    if (!userId) return nickname ?? undefined;
    const ov = settings.plain.users?.[userId];
    if (!ov) return nickname ?? undefined;
    if (hasFlag(ov.flags, OverrideFlags.DisableNicks)) {
        return ov.username || undefined;
    }
    if (hasFlag(ov.flags, OverrideFlags.PreferServerNicks) && nickname) {
        return nickname;
    }
    return ov.username || nickname || undefined;
}

function applyToUserObject(user: Record<string, any> | undefined): boolean {
    if (!user || typeof user.id !== "string") return false;
    const ov = settings.plain.users?.[user.id];
    if (!ov) return false;
    let changed = false;
    if (ov.username && (user.global_name !== ov.username || user.username !== ov.username)) {
        user.global_name = ov.username;
        user.username = ov.username;
        changed = true;
    }
    if (ov.pronouns && user.pronouns !== ov.pronouns) {
        user.pronouns = ov.pronouns;
        changed = true;
    }
    if (ov.bannerColor) {
        const parsed = parseInt(ov.bannerColor, 16);
        if (!Number.isNaN(parsed) && user.accent_color !== parsed) {
            user.accent_color = parsed;
            changed = true;
        }
    }
    if (ov.decoration) {
        const deco = typeof ov.decoration === "string"
            ? { asset: ov.decoration, sku_id: "" }
            : { asset: ov.decoration.asset ?? "", sku_id: ov.decoration.skuId };
        if (user.avatar_decoration_data?.asset !== deco.asset || user.avatar_decoration_data?.sku_id !== deco.sku_id) {
            user.avatar_decoration_data = deco;
            changed = true;
        }
    }
    if (ov.nameplate && typeof ov.nameplate === "object" && ov.nameplate.asset) {
        const current = user.collectibles && typeof user.collectibles === "object" ? user.collectibles : {};
        const nameplate = {
            sku_id: ov.nameplate.skuId,
            asset: ov.nameplate.asset,
            label: ov.nameplate.label ?? "",
            palette: ov.nameplate.palette ?? "cobalt",
        };
        if (Object.entries(nameplate).some(([key, value]) => current.nameplate?.[key] !== value)) {
            user.collectibles = { ...current, nameplate };
            changed = true;
        }
    }
    if (hasFlag(ov.flags, OverrideFlags.UseDefaultAvatar) && user.avatar !== null) {
        user.avatar = null;
        changed = true;
    }
    if (ov.tag === "NONE") {
        if (user.bot) { user.bot = false; changed = true; }
        if (user.system) { user.system = false; changed = true; }
    } else if (ov.tag === "BOT") {
        if (!user.bot) { user.bot = true; changed = true; }
    } else if (ov.tag === "OFFICIAL") {
        if (!user.bot) { user.bot = true; changed = true; }
        if (!user.system) { user.system = true; changed = true; }
    } else if (ov.tag === "SERVER") {
        if (!user.system) { user.system = true; changed = true; }
    }
    return changed;
}

function applyToMember(userId: string | undefined, member: Record<string, any> | undefined): boolean {
    if (!userId || !member || typeof member !== "object") return false;
    const ov = settings.plain.users?.[userId];
    if (!ov) return false;
    let changed = false;
    const nextNick = getEffectiveName(userId, member.nick);
    if (hasFlag(ov.flags, OverrideFlags.DisableNicks)) {
        const target = ov.username || null;
        if (member.nick !== target) {
            member.nick = target;
            changed = true;
        }
    } else if (nextNick && nextNick !== member.nick && (!hasFlag(ov.flags, OverrideFlags.PreferServerNicks) || !member.nick)) {
        member.nick = nextNick;
        changed = true;
    }
    if (member.avatar && (hasFlag(ov.flags, OverrideFlags.DisableServerAvatars) || hasFlag(ov.flags, OverrideFlags.UseDefaultAvatar))) {
        member.avatar = null;
        changed = true;
    }
    if (hasFlag(ov.flags, OverrideFlags.DisableServerBanners) && member.banner) {
        member.banner = null;
        changed = true;
    }
    return changed;
}

function applyToMemberList(members: unknown, nested = false): boolean {
    if (!Array.isArray(members)) return false;
    let changed = false;
    for (const entry of members) {
        if (nested && !entry?.member) continue;
        const m = entry?.member ?? entry;
        if (!m || typeof m !== "object") continue;
        if (applyToUserObject(m.user)) changed = true;
        if (applyToMember(m.user?.id ?? m.user_id ?? entry.user_id, m)) changed = true;
    }
    return changed;
}

function applyGuildMembers(data: Record<string, any>) {
    const changed = applyToMemberList(data?.members ?? data?.updated_members);
    if (applyToMemberList(data?.voice_states ?? data?.updated_voice_states, true) || changed) return data;
}

function applySnapshot(data: Record<string, any>) {
    if (!data || typeof data !== "object") return;
    let changed = applyToUserObject(data.user);
    if (Array.isArray(data.users)) {
        for (const user of data.users) {
            if (applyToUserObject(user)) changed = true;
        }
    }
    if (Array.isArray(data.guilds)) {
        for (const guild of data.guilds) {
            if (applyGuildMembers(guild)) changed = true;
        }
    }
    if (Array.isArray(data.merged_members)) {
        for (const members of data.merged_members) {
            if (applyToMemberList(members)) changed = true;
        }
    }
    if (Array.isArray(data.private_channels)) {
        for (const channel of data.private_channels) {
            if (!Array.isArray(channel?.recipients)) continue;
            for (const user of channel.recipients) {
                if (applyToUserObject(user)) changed = true;
            }
        }
    }
    if (changed) return data;
}

function applyToMessage(data: Record<string, any>) {
    if (!data || typeof data !== "object") return;
    const patch: Record<string, any> = {};
    if (applyToUserObject(data.author)) patch.author = data.author;
    if (applyToMember(data.author?.id, data.member)) patch.member = data.member;
    const reply = data.referenced_message;
    if (reply && typeof reply === "object") {
        if (applyToUserObject(reply.author)) patch.referenced_message = reply;
        if (applyToMember(reply.author?.id, reply.member)) patch.referenced_message = reply;
    }
    if (Array.isArray(data.mentions)) {
        for (const mention of data.mentions) {
            if (applyToUserObject(mention)) patch.mentions = data.mentions;
            if (applyToMember(mention?.id, mention?.member)) patch.mentions = data.mentions;
        }
    }
    if (Object.keys(patch).length) return patch;
}

const settings = definePluginSettings({}).withPrivateSettings<{
    users?: Record<string, Partial<UserOverride>>;
}>();

let active = false;

function syncNativeOverrides(): void {
    if (!active) return;
    const users = settings.plain.users ?? {};
    const colors: Record<string, { color: string; overrideRoleColor: boolean; }> = {};
    const banners: Record<string, string> = {};
    const images: Record<string, LocalImages & { decoration?: string; preferServer: boolean; }> = {};
    for (const userId of new Set([...Object.keys(users), ...Object.keys(localImages)])) {
        const ov = users[userId] ?? {};
        if (!ov || typeof ov !== "object") continue;
        const preferServer = hasFlag(ov.flags, OverrideFlags.KeepServerAvatar)
            && !hasFlag(ov.flags, OverrideFlags.DisableServerAvatars) && !hasFlag(ov.flags, OverrideFlags.UseDefaultAvatar);
        const local = localImages[userId];
        const avatar = avatarOverride(userId, ov, local?.avatar);
        const banner = local?.banner;
        const decoration = getDecorationPreviewUrl(ov.decoration);
        if (avatar || banner || decoration) images[userId] = { avatar, banner, decoration, preferServer };
        if (typeof ov.usernameColor === "string" && /^[0-9a-f]{6}$/i.test(ov.usernameColor)) {
            colors[userId] = {
                color: ov.usernameColor.toLowerCase(),
                overrideRoleColor: hasFlag(ov.flags, OverrideFlags.OverrideRoleColor),
            };
        }
        if (typeof ov.bannerUrl === "string" && /^https:\/\//i.test(ov.bannerUrl.trim())) {
            banners[userId] = ov.bannerUrl.trim();
        }
    }
    setEditUserColors?.(colors);
    setEditUserBanners?.(Object.keys(banners).length ? banners : null);
    equicord.native.setEditUserImages?.(Object.keys(images).length ? images : null);
    refreshMemberListDecorators();
    refreshMessageDecorations();
}

function sanitizeOverride(raw: unknown): Partial<UserOverride> | null {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const input = raw as Record<string, any>;
    const clean: Partial<UserOverride> = {};
    for (const key of ["username", "pronouns", "avatarUrl", "bannerUrl"] as const) {
        if (typeof input[key] === "string" && input[key].trim()) {
            const val = input[key].trim();
            if ((key === "avatarUrl" || key === "bannerUrl") && !/^https?:\/\//i.test(val)) continue;
            clean[key] = val;
        }
    }
    for (const key of ["usernameColor", "bannerColor"] as const) {
        if (typeof input[key] === "string") {
            const hex = input[key].trim().replace(/^#/, "").toLowerCase();
            if (/^[0-9a-f]{6}$/.test(hex)) clean[key] = hex;
        }
    }
    for (const { key } of COSMETIC_TYPES) {
        const val = input[key];
        if (typeof val === "string" && val.trim()) {
            clean[key] = val.trim();
        } else if (val && typeof val === "object" && typeof val.skuId === "string" && SNOWFLAKE_RE.test(val.skuId)) {
            clean[key] = {
                skuId: val.skuId,
                name: typeof val.name === "string" ? val.name : undefined,
                asset: typeof val.asset === "string" ? val.asset : undefined,
                label: typeof val.label === "string" ? val.label : undefined,
                palette: typeof val.palette === "string" ? val.palette : undefined,
            };
        }
    }
    if (typeof input.tag === "string" && TAG_OPTIONS.some(opt => opt.value === input.tag)) {
        clean.tag = input.tag as UserTag;
    }
    if (typeof input.flags === "number" && Number.isFinite(input.flags)) {
        clean.flags = (input.flags & 0xff) as OverrideFlags;
    }
    return Object.values(clean).some(Boolean) ? clean : null;
}

function openUserEditModal(userId: string): void {
    const user = UserStore.getUser(userId);
    const original: UserOverride = { ...emptyOverride, ...settings.plain.users?.[userId] };
    let override: UserOverride = { ...original };
    let local = { ...localImages[userId] };
    let tab: Tab = "name";
    let shopLink = "";
    let copyUserId = "";
    let busy = false;
    let error: { tab?: Tab; message: string; } | undefined;

    const toggleFlag = (flag: OverrideFlags, value: string) => {
        const enabled = value === "true" || (value !== "false" && !hasFlag(override.flags, flag));
        override.flags = enabled ? override.flags | flag : override.flags & ~flag;
    };

    const buildBody = (): Equicord.UiNode => {
        const children: Equicord.UiNode[] = [{ type: "tabs", items: TABS, active: tab, action: "tab" }];
        if (error && (!error.tab || error.tab === tab)) children.push({ type: "notice", color: "danger", text: error.message });
        if (tab === "name") {
            children.push(
                { type: "heading", title: "Display Name" },
                { type: "input", id: "username", value: override.username, placeholder: user?.global_name || user?.username || "", action: "username" },
                { type: "heading", title: "Username Colour" },
                { type: "color", id: "usernameColor", value: override.usernameColor ? `#${override.usernameColor}` : "", placeholder: "Default", action: "usernameColor" },
                { type: "switch", id: "overrideRoleColor", label: "Override server role colours", description: "Use the custom username colour even when the user has a coloured role.", value: hasFlag(override.flags, OverrideFlags.OverrideRoleColor), disabled: !override.usernameColor, action: "overrideRoleColor" },
            );
        } else if (tab === "avatar" || tab === "banner") {
            const useDefault = tab === "avatar" && hasFlag(override.flags, OverrideFlags.UseDefaultAvatar);
            const urlKey = tab === "avatar" ? "avatarUrl" : "bannerUrl";
            children.push({ type: "heading", title: tab === "avatar" ? "Avatar Image" : "Banner Image" });
            if (tab === "avatar") {
                children.push({
                    type: "avatar", size: 80,
                    src: avatarOverride(userId, override, local.avatar) ?? avatarUrlFor(userId, user).url,
                    decorationSrc: getDecorationPreviewUrl(override.decoration),
                });
            } else if (local.banner || override.bannerUrl.startsWith("https://")) {
                children.push({ type: "image", src: local.banner || override.bannerUrl, width: 300, height: 106 });
            }
            if (useDefault) {
                children.push({ type: "text", text: "Using Discord's default avatar.", color: "muted" });
            } else {
                children.push(
                    { type: "input", id: urlKey, value: override[urlKey], placeholder: `Optional ${tab} URL`, action: urlKey },
                    { type: "button", id: "uploadImage", label: "Upload Image", variant: "secondary", disabled: busy, action: "uploadImage" },
                    { type: "button", id: "resetImage", label: "Reset Image", variant: "secondary", disabled: !override[urlKey] && !local[tab], action: "resetImage" },
                );
            }
            if (tab === "avatar") {
                children.push({ type: "switch", id: "useDefaultAvatar", label: "Use Discord's default avatar", description: "Show the default Discord avatar for this user in every server and DM.", value: useDefault, action: "useDefaultAvatar" });
            } else {
                children.push(
                    { type: "heading", title: "Banner Colour" },
                    { type: "color", id: "bannerColor", value: override.bannerColor ? `#${override.bannerColor}` : "", placeholder: "Default", action: "bannerColor" },
                );
            }
        } else {
            const decoPreview = getDecorationPreviewUrl(override.decoration);
            const cosmeticRows: Equicord.UiNode[] = COSMETIC_TYPES.map(({ key, label }) => {
                const value = override[key];
                const sku = typeof value === "object" ? value.skuId : value;
                const name = typeof value === "object" ? value.name : undefined;
                const rowChildren: Equicord.UiNode[] = [];
                if (key === "decoration" && decoPreview) {
                    rowChildren.push({ type: "image", src: decoPreview, size: 32 });
                }
                rowChildren.push({
                    type: "stack",
                    gap: 2,
                    flexGrow: 1,
                    children: [
                        { type: "text", text: label, weight: 600 },
                        { type: "text", text: name ? `${name} (SKU ${sku})` : sku || "Discord default", color: "muted", size: 12 },
                    ],
                });
                if (value) {
                    rowChildren.push({
                        type: "button",
                        id: `reset-${key}`,
                        label: "Reset",
                        variant: "secondary",
                        size: "small",
                        disabled: busy,
                        action: `reset-cosmetic:${key}`,
                    });
                }
                return { type: "row", gap: 8, align: "center", children: rowChildren };
            });

            children.push(
                { type: "heading", title: "Pronouns" },
                { type: "input", id: "pronouns", value: override.pronouns, placeholder: "Enter pronouns", action: "pronouns" },
                { type: "divider" },
                { type: "heading", title: "Cosmetic Overrides" },
                { type: "card", gap: 8, padding: 10, bordered: true, children: cosmeticRows },
                { type: "heading", title: "Add From the Shop", description: "Paste a Discord Shop share link or enter a SKU ID." },
                {
                    type: "row",
                    gap: 8,
                    align: "center",
                    children: [
                        { type: "input", id: "shopLink", value: shopLink, placeholder: "Shop link or SKU ID", action: "shopLink" },
                        { type: "button", id: "applyShop", label: "Apply Item", variant: "secondary", disabled: busy || !shopLink.trim(), action: "applyShop" },
                    ],
                },
                { type: "heading", title: "Copy From a User", description: "Copy equipped cosmetics from another Discord user ID." },
                {
                    type: "row",
                    gap: 8,
                    align: "center",
                    children: [
                        { type: "input", id: "copyUserId", value: copyUserId, placeholder: "User ID", action: "copyUserId" },
                        { type: "button", id: "copyUser", label: "Copy Cosmetics", variant: "secondary", disabled: busy || !copyUserId.trim(), action: "copyUser" },
                    ],
                },
                { type: "divider" },
                { type: "heading", title: "Message Tag" },
                { type: "select", id: "tag", value: override.tag, options: TAG_OPTIONS, action: "tag" },
            );
        }
        if (tab !== "profile") {
            const [hideFlag, preferFlag, noun] = GUILD_OPTIONS[tab];
            const disabled = tab === "avatar" && hasFlag(override.flags, OverrideFlags.UseDefaultAvatar);
            children.push(
                { type: "divider" },
                { type: "switch", id: "hideServer", label: `Hide server ${noun}`, value: hasFlag(override.flags, hideFlag), disabled, action: "hideServer" },
                { type: "switch", id: "preferServer", label: `Prefer server ${noun} over the override`, value: hasFlag(override.flags, preferFlag), disabled: disabled || hasFlag(override.flags, hideFlag), action: "preferServer" },
            );
        }
        return { type: "stack", gap: 12, children };
    };

    const modal = openModal({
        title: `Edit User ${user?.username ?? userId}`,
        size: "lg",
        body: buildBody(),
        footer: [
            { id: "reset", label: "Reset All", variant: "critical-primary", action: "reset" },
            { id: "save", label: "Save", variant: "primary", action: "save" },
        ],
        async onAction(action, value) {
            if (busy || !active) return;
            const text = value ?? "";
            if (action === "tab") {
                tab = text as Tab;
            } else if (action === "save") {
                const next = { ...override };
                for (const key of ["username", "pronouns", "avatarUrl", "bannerUrl"] as const) next[key] = next[key].trim();
                const badKind = (["avatar", "banner"] as const).find(kind => {
                    const key = kind === "avatar" ? "avatarUrl" : "bannerUrl";
                    return next[key] && next[key] !== original[key] && !/^https?:\/\//i.test(next[key]);
                });
                if (badKind) {
                    error = { tab: badKind, message: "Image URLs must start with http:// or https://." };
                    tab = badKind;
                } else {
                    const previous = localImages[userId];
                    if (previous?.avatar !== local.avatar || previous?.banner !== local.banner) {
                        const updated = { ...localImages };
                        if (local.avatar || local.banner) updated[userId] = local;
                        else delete updated[userId];
                        busy = true;
                        try {
                            await DataStore.set(IMAGE_KEY, updated);
                            if (!active) return;
                            localImages = updated;
                        } catch {
                            error = { message: "Could not save images." };
                            modal.update({ body: buildBody() });
                            return;
                        } finally {
                            busy = false;
                        }
                    }
                    const users = settings.store.users ??= {};
                    if (Object.values(next).some(Boolean)) users[userId] = next;
                    else delete users[userId];
                    syncNativeOverrides();
                    modal.close();
                    showToast?.("User edits saved.", "success");
                    return;
                }
            } else if (action === "reset") {
                override = { ...emptyOverride };
                local = {};
                error = undefined;
            } else if (action === "uploadImage" && (tab === "avatar" || tab === "banner")) {
                const kind = tab;
                busy = true;
                try {
                    const file = (await pickFiles({ accept: ".png,.jpg,.jpeg,.webp,.gif" }))?.[0];
                    if (!file || !active) return;
                    if (file.bytes.length > MAX_IMAGE_BYTES) {
                        error = { tab: kind, message: "Choose an image up to 8 MiB." };
                    } else {
                        local[kind] = await prepareImage(file.bytes, kind);
                        if (!active) return;
                        override[kind === "avatar" ? "avatarUrl" : "bannerUrl"] = "";
                        error = undefined;
                    }
                } catch {
                    error = { tab: kind, message: "Could not read this image." };
                } finally {
                    busy = false;
                }
            } else if (action === "username" || action === "pronouns" || action === "avatarUrl" || action === "bannerUrl") {
                override[action] = text;
                if (action === "avatarUrl" || action === "bannerUrl") {
                    if (text.trim()) delete local[action === "avatarUrl" ? "avatar" : "banner"];
                    error = undefined;
                }
            } else if (action === "shopLink") {
                shopLink = text;
            } else if (action === "copyUserId") {
                copyUserId = text;
            } else if (action === "applyShop") {
                const sku = getShopSku(shopLink);
                if (!sku) {
                    error = { tab: "profile", message: "Paste a Discord Shop share link or enter a SKU ID." };
                } else {
                    busy = true;
                    error = undefined;
                    modal.update({ body: buildBody() });
                    try {
                        const product = await fetchShopProduct(sku);
                        if (!product) {
                            error = { tab: "profile", message: "Could not load that shop item." };
                        } else {
                            const matched = product.items.filter(item => String(item?.sku_id ?? item?.skuId) === sku);
                            const source = matched.length ? matched : product.items;
                            let applied = false;
                            for (const { key, type } of COSMETIC_TYPES) {
                                const item = source.find(entry => entry?.type === type);
                                if (!item) continue;
                                override[key] = {
                                    skuId: String(item.sku_id ?? item.skuId ?? sku),
                                    name: product.name,
                                    asset: item.asset,
                                    label: item.label,
                                    palette: item.palette,
                                };
                                applied = true;
                            }
                            if (!applied) error = { tab: "profile", message: "That shop item has no supported cosmetics." };
                            else shopLink = "";
                        }
                    } catch {
                        error = { tab: "profile", message: "Could not load that shop item." };
                    } finally {
                        busy = false;
                    }
                }
            } else if (action === "copyUser") {
                const id = copyUserId.trim();
                if (!SNOWFLAKE_RE.test(id)) {
                    error = { tab: "profile", message: "Enter a Discord user ID." };
                } else {
                    busy = true;
                    error = undefined;
                    modal.update({ body: buildBody() });
                    try {
                        const cosmetics = await fetchProfileCosmetics(id);
                        if (!Object.keys(cosmetics).length) {
                            error = { tab: "profile", message: "That user has no equipped cosmetics to copy." };
                        } else {
                            for (const { key } of COSMETIC_TYPES) {
                                const nextVal = cosmetics[key];
                                if (nextVal) override[key] = nextVal;
                            }
                            copyUserId = "";
                        }
                    } catch {
                        error = { tab: "profile", message: "Could not load that user's profile." };
                    } finally {
                        busy = false;
                    }
                }
            } else if (action.startsWith("reset-cosmetic:")) {
                const key = action.slice("reset-cosmetic:".length) as CosmeticKey;
                if (COSMETIC_TYPES.some(item => item.key === key)) override[key] = "";
            } else if (action === "usernameColor" || action === "bannerColor") {
                const hex = text.trim().replace(/^#/, "").toLowerCase();
                if (!hex || /^[0-9a-f]{6}$/.test(hex)) override[action] = hex;
            } else if (action === "tag") {
                override.tag = text as UserTag;
            } else if (action === "resetImage" && (tab === "avatar" || tab === "banner")) {
                delete local[tab];
                override[tab === "avatar" ? "avatarUrl" : "bannerUrl"] = "";
                error = undefined;
            } else if (action === "overrideRoleColor") {
                toggleFlag(OverrideFlags.OverrideRoleColor, text);
            } else if (action === "useDefaultAvatar") {
                toggleFlag(OverrideFlags.UseDefaultAvatar, text);
                error = undefined;
            } else if ((action === "hideServer" || action === "preferServer") && tab !== "profile") {
                toggleFlag(GUILD_OPTIONS[tab][action === "hideServer" ? 0 : 1], text);
            }
            modal.update({ body: buildBody() });
        },
    });
}

const addEditUser: NavContextMenuPatchCallback = (children, { userId }) => {
    if (!userId) return;
    children.push({
        id: "vc-edit-user",
        label: "Edit User",
        onClick: () => openUserEditModal(userId),
    });
};

definePlugin({
    name: "EditUsers",
    description: "Customize how users appear in your Discord client.",
    tags: ["Appearance", "Customisation"],
    authors: [Devs.Ven],
    isVencord: true,
    settings,

    settingsAboutComponent() {
        const count = Object.keys(settings.plain.users ?? {}).length;
        return {
            type: "stack",
            gap: 8,
            children: [
                { type: "heading", title: "User Edits Backup" },
                { type: "text", text: `Back up or restore saved user overrides (${count} ${count === 1 ? "user" : "users"}). Import merges matching user IDs.`, color: "muted" },
                {
                    type: "row",
                    gap: 8,
                    children: [
                        { type: "button", id: "import-edits", label: "Import Backup", variant: "secondary", action: "import" },
                        { type: "button", id: "export-edits", label: "Export Backup", variant: "secondary", disabled: count === 0, action: "export" },
                    ],
                },
                { type: "heading", title: "Local Images" },
                {
                    type: "row",
                    gap: 8,
                    children: [
                        { type: "button", id: "import-images", label: "Import Images", variant: "secondary", action: "import-images" },
                        { type: "button", id: "export-images", label: "Export Images", variant: "secondary", action: "export-images" },
                    ],
                },
            ],
        };
    },

    async onAboutAction(action) {
        if (action === "export-images") {
            try {
                const saved = await DataStore.get<Record<string, LocalImages>>(IMAGE_KEY);
                if (!saved || !Object.keys(saved).length) return showToast?.("No local images to export.", "warning");
                await equicord.files.saveJson("edit-users-images.json", JSON.stringify(saved));
            } catch {
                showToast?.("Could not export local images.", "danger");
            }
        } else if (action === "import-images") {
            try {
                const file = (await pickFiles({ accept: ".json" }))?.[0];
                if (!file) return;
                const source = JSON.parse(new TextDecoder().decode(file.bytes));
                if (!source || typeof source !== "object" || Array.isArray(source)) throw new Error("Invalid backup.");
                const legacyKind = file.name.toLowerCase().startsWith("edit-users-banners") ? "banner" : "avatar";
                const changes: Record<string, LocalImages> = {};
                for (const [id, value] of Object.entries(source)) {
                    const entry = typeof value === "string" ? { [legacyKind]: value } : value;
                    if (!SNOWFLAKE_RE.test(id) || !entry || typeof entry !== "object" || !("avatar" in entry || "banner" in entry))
                        throw new Error("Invalid image entry.");
                    const images: LocalImages = {};
                    for (const kind of ["avatar", "banner"] as const) {
                        if (!(kind in entry)) continue;
                        const data = (entry as LocalImages)[kind];
                        if (typeof data !== "string" || !/^data:image\/(png|jpeg|gif|webp);base64,/.test(data))
                            throw new Error("Invalid image data.");
                        const encoded = data.slice(data.indexOf(",") + 1);
                        if (encoded.length > Math.ceil(MAX_IMAGE_BYTES / 3) * 4) throw new Error("Image is too large.");
                        images[kind] = await prepareImage(Uint8Array.fromBase64(encoded), kind);
                    }
                    changes[id] = images;
                }
                const updated = await DataStore.get<Record<string, LocalImages>>(IMAGE_KEY) ?? {};
                for (const [id, images] of Object.entries(changes)) updated[id] = { ...updated[id], ...images };
                await DataStore.set(IMAGE_KEY, updated);
                if (active) {
                    localImages = updated;
                    syncNativeOverrides();
                }
                showToast?.("Imported local images.", "success");
            } catch {
                showToast?.("Could not import local images.", "danger");
            }
        } else if (action === "export") {
            const payload = JSON.stringify({ version: 1, users: settings.plain.users ?? {} }, null, 2);
            void equicord.files.saveJson("edit-users-backup.json", payload).then(saved => {
                if (saved) showToast?.("Exported user edits backup.", "success");
            }).catch(() => showToast?.("Failed to export user edits backup.", "critical"));
        } else if (action === "import") {
            void equicord.files.pickJson().then(raw => {
                if (!raw) return;
                const parsed = JSON.parse(raw);
                const source = parsed && typeof parsed === "object" && parsed.users && typeof parsed.users === "object"
                    ? parsed.users
                    : parsed;
                if (!source || typeof source !== "object" || Array.isArray(source)) {
                    showToast?.("Invalid user edits backup file.", "danger");
                    return;
                }
                const users = settings.store.users ??= {};
                let imported = 0;
                for (const [id, entry] of Object.entries(source)) {
                    if (!SNOWFLAKE_RE.test(id)) continue;
                    const clean = sanitizeOverride(entry);
                    if (!clean) continue;
                    users[id] = clean;
                    imported++;
                }
                syncNativeOverrides();
                equicord.refreshSettingsTab();
                showToast?.(`Imported overrides for ${imported} ${imported === 1 ? "user" : "users"}.`, "success");
            }).catch(() => showToast?.("Could not read user edits backup.", "critical"));
        }
    },

    contextMenus: {
        "user-context": addEditUser,
        "user-profile-overflow-menu": addEditUser,
    },

    renderMessageAccessory({ message, channelId, messageId }) {
        const patch = applyToMessage(message);
        if (patch) updateMessage(channelId, messageId, patch);
        return null;
    },

    renderMemberListDecorator({ user }) {
        const hex = user?.id ? settings.plain.users?.[user.id]?.usernameColor : undefined;
        if (!hex || !/^[0-9a-f]{6}$/i.test(hex)) return null;
        return { text: "●", color: `#${hex}`, tooltip: `#${hex}`, onClick: () => openUserEditModal(user.id) };
    },

    async start() {
        active = true;
        const saved = await DataStore.get<Record<string, LocalImages>>(IMAGE_KEY);
        if (!active) return;
        localImages = saved ?? {};
        syncNativeOverrides();
    },

    stop() {
        active = false;
        localImages = {};
        setEditUserColors?.(null);
        setEditUserBanners?.(null);
        equicord.native.setEditUserImages?.(null);
        refreshMemberListDecorators();
        refreshMessageDecorations();
    },

    gatewayBefore: {
        READY: applySnapshot,
        READY_SUPPLEMENTAL: applySnapshot,
        GUILD_MEMBER_LIST_UPDATE(data: Record<string, any>) {
            if (!Array.isArray(data?.ops)) return;
            let changed = false;
            for (const op of data.ops) {
                if (applyToMemberList(op?.items)) changed = true;
                if (op?.item?.member && applyToMemberList([op.item.member])) changed = true;
            }
            if (changed) return data;
        },
        GUILD_CREATE: applyGuildMembers,
        PASSIVE_UPDATE_V1: applyGuildMembers,
        PASSIVE_UPDATE_V2: applyGuildMembers,
        THREAD_MEMBERS_UPDATE(data: Record<string, any>) {
            if (applyToMemberList(data?.added_members, true)) return data;
        },
        GUILD_MEMBERS_CHUNK(data: Record<string, any>) {
            if (applyToMemberList(data?.members)) return data;
        },
        MESSAGE_CREATE(data: Record<string, any>) {
            if (applyToMessage(data)) return data;
        },
        MESSAGE_UPDATE(data: Record<string, any>) {
            if (applyToMessage(data)) return data;
        },
        GUILD_MEMBER_UPDATE(data: Record<string, any>) {
            if (!data || typeof data !== "object") return;
            let changed = applyToUserObject(data.user);
            if (applyToMember(data.user?.id, data)) changed = true;
            if (changed) return data;
        },
        GUILD_MEMBER_ADD(data: Record<string, any>) {
            if (!data || typeof data !== "object") return;
            let changed = applyToUserObject(data.user);
            if (applyToMember(data.user?.id, data)) changed = true;
            if (changed) return data;
        },
        TYPING_START(data: Record<string, any>) {
            if (!data?.member) return;
            let changed = applyToUserObject(data.member.user);
            if (applyToMember(data.user_id ?? data.member.user?.id, data.member)) changed = true;
            if (changed) return data;
        },
        VOICE_STATE_UPDATE(data: Record<string, any>) {
            if (!data?.member) return;
            let changed = applyToUserObject(data.member.user);
            if (applyToMember(data.user_id ?? data.member.user?.id, data.member)) changed = true;
            if (changed) return data;
        },
        MESSAGE_REACTION_ADD(data: Record<string, any>) {
            if (!data?.member) return;
            let changed = applyToUserObject(data.member.user);
            if (applyToMember(data.user_id ?? data.member.user?.id, data.member)) changed = true;
            if (changed) return data;
        },
        USER_UPDATE(data: Record<string, any>) {
            if (applyToUserObject(data)) return data;
        },
    },
});
