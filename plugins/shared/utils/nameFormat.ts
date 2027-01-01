import { RelationshipStore } from "@api/Stores";
import { getLegacyUserSetting } from "@api/UserSettings";

export const CUSTOM_NICKNAMES_KEY = "SMYNCustomNicknames";
const DEFAULT_TEMPLATE = "{custom, friend, nick} [{display}] (@{user})";
const SYMBOL_PATTERN = /^[^\w\s]{1,3}$/u;
const TEMPLATE_PATTERN = /(?:\{(?:custom|friend|nick|display|user)(?:,\s*(?:custom|friend|nick|display|user))*\})/iu;

interface NameSettings {
    includedNames?: string;
    discriminators?: boolean;
    truncateAllNamesWithStreamerMode?: boolean;
    friendNameOnlyInDirectMessages?: boolean;
    customNameOnlyInDirectMessages?: boolean;
    removeDuplicates?: boolean;
}

interface RenderedPart {
    prefix: string;
    name: string;
    type: string;
    suffix: string;
}

function splitTemplate(template: string): string[] {
    return template.trim().split(/(?<!,\s*)\s+/).filter(Boolean);
}

function parseTemplateItem(entry: string) {
    const [prefix, suffix] = entry.split(TEMPLATE_PATTERN);
    const body = entry.slice(prefix?.length ?? 0, suffix ? entry.length - suffix.length : entry.length);
    const keys = body.trim().replace(/[{}]/g, "").split(/,\s*/).map(s => s.trim().toLowerCase()).filter(Boolean);
    return {
        prefix: prefix ? prefix.trim() : "",
        suffix: suffix ? suffix.trim() : "",
        keys,
    };
}

export function isValidTemplate(value: string): boolean {
    const items = splitTemplate(value);
    if (!items.length || items.length > 4) return false;
    return !items.some(item => {
        const { prefix, suffix, keys } = parseTemplateItem(item);
        return (
            prefix.length > 3
            || suffix.length > 3
            || (Boolean(prefix) && !SYMBOL_PATTERN.test(prefix))
            || (Boolean(suffix) && !SYMBOL_PATTERN.test(suffix))
            || !keys.length
            || keys.length > 5
            || keys.some(k => !["custom", "friend", "nick", "display", "user"].includes(k))
        );
    });
}

export function resolveAuthorNameParts(
    settings: NameSettings,
    customNicknames: Record<string, string>,
    author: Record<string, any>,
    nick: string | null,
    inGuild: boolean,
    isWebhook = false,
): RenderedPart[] | null {
    if (!author || typeof author.username !== "string") return null;
    const streamerMode = equicord.native.streamerMode?.() ?? Boolean(getLegacyUserSetting("streamer_mode", false));
    const userId = String(author.id ?? "");
    const isBot = Boolean(author.bot);
    const hasBotDisc = isBot && author.discriminator && !isNaN(Number(author.discriminator)) && Number(author.discriminator) !== 0;

    function maybeTruncate(name: string | null, rawUsername: string, streamerMode: boolean): string | null {
        if (!name) return null;
        if (streamerMode && (settings.truncateAllNamesWithStreamerMode !== false || name.toLowerCase() === rawUsername.toLowerCase())) {
            return name[0] + "...";
        }
        return name;
    }

    const rawUser = settings.discriminators !== false && hasBotDisc ? `${author.username}#${author.discriminator}` : author.username;
    const userVal = streamerMode ? author.username[0] + "..." : rawUser;

    const rawDisplay = settings.discriminators !== false && hasBotDisc
        ? author.username
        : (typeof author.global_name === "string" && author.global_name ? author.global_name : null);
    const displayVal = maybeTruncate(rawDisplay, author.username, streamerMode);

    const rawNick = !isWebhook && typeof nick === "string" && nick ? nick : null;
    const nickVal = maybeTruncate(rawNick, author.username, streamerMode);

    const rel = !isWebhook && userId ? RelationshipStore.getRelationship(userId) : undefined;
    const rawFriend = typeof rel?.nickname === "string" && rel.nickname ? rel.nickname : null;
    const friendVal = (inGuild && settings.friendNameOnlyInDirectMessages)
        ? null
        : maybeTruncate(rawFriend, author.username, streamerMode);

    const rawCustom = !isWebhook && userId && customNicknames[userId] ? customNicknames[userId] : null;
    const customVal = (inGuild && settings.customNameOnlyInDirectMessages)
        ? null
        : maybeTruncate(rawCustom, author.username, streamerMode);

    const values: Record<string, string | null> = {
        custom: customVal,
        friend: friendVal,
        nick: nickVal,
        display: displayVal,
        user: userVal,
    };

    const rawTemplate = settings.includedNames || DEFAULT_TEMPLATE;
    const template = isValidTemplate(rawTemplate) ? rawTemplate : DEFAULT_TEMPLATE;
    const items = splitTemplate(template);
    const outputs: (RenderedPart | null)[] = [];

    for (const item of items) {
        const { prefix, suffix, keys } = parseTemplateItem(item);
        let chosenName: string | null = null;
        let chosenType = "";
        for (const k of keys) {
            if (!(k in values)) continue;
            if (values[k]) {
                chosenName = values[k];
                chosenType = k;
                break;
            }
        }
        if (chosenName) {
            outputs.push({ prefix, name: chosenName, type: chosenType, suffix });
        }
    }

    if (!outputs.length) {
        outputs.push({ prefix: "", name: userVal || "Unknown", type: "user", suffix: "" });
    }

    if (settings.removeDuplicates !== false) {
        const uniqueCount = new Set(outputs.filter(Boolean).map(p => p!.name.toLowerCase())).size;
        const prioritizeUsername = uniqueCount > 1;
        for (let i = outputs.length - 1; i > 0; i--) {
            const later = outputs[i];
            if (!later) continue;
            for (let j = i - 1; j >= 0; j--) {
                const earlier = outputs[j];
                if (!earlier) continue;
                if (later.name.toLowerCase() === earlier.name.toLowerCase()) {
                    if (later.type === "user" && prioritizeUsername) {
                        outputs[j] = null;
                    } else {
                        outputs[i] = null;
                        break;
                    }
                }
            }
        }
    }

    const remaining = outputs.filter((p): p is RenderedPart => p !== null);
    return remaining.length ? remaining : null;
}
