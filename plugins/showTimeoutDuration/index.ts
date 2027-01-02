import { refreshMessageDecorations } from "@api/MessageDecorations";
import { definePluginSettings } from "@api/Settings";
import { GuildStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { memberEvents } from "@utils/memberEvents";
import definePlugin, { OptionType } from "@utils/types";

const DisplayStyle = {
    Tooltip: "tooltip",
    Inline: "ssalggnikool",
} as const;

const settings = definePluginSettings({
    displayStyle: {
        description: "How to display the timeout duration",
        type: OptionType.SELECT,
        onChange: () => refreshMessageDecorations(),
        options: [
            { label: "In the Tooltip", value: DisplayStyle.Tooltip },
            { label: "Next to the timeout icon", value: DisplayStyle.Inline, default: true },
        ],
    },
});

const timeouts = new Map<string, number>();
const timers = new Map<string, number>();

function recordMember(guildId: string, m: Record<string, any>): void {
    const uid = m?.user?.id ?? m?.user_id;
    if (!uid || !("communication_disabled_until" in m)) return;
    const key = `${guildId}:${uid}`;
    const until = Date.parse(m.communication_disabled_until) || 0;
    const old = timeouts.get(key);
    if (old === until) return;
    if (timeouts.size >= 4096) timeouts.delete(timeouts.keys().next().value!);
    timeouts.set(key, until);
    if (old || until > Date.now()) refreshMessageDecorations(uid);
}

function hydrateFromStores(): void {
    for (const g of GuildStore.getGuilds()) {
        if (typeof g?.id === "string" && Array.isArray(g.members)) {
            for (const m of g.members) recordMember(g.id, m);
        }
    }
}

const tooltip = "{username} has $[](countdown) remaining in time-out.";
const units = ["{days, number}d", "{hours, number}h", "{minutes, number}m", "{seconds, number}s"];
let locale: string | undefined;
let labels: Record<string, string> = {};

function formatRemaining(ms: number): string {
    const seconds = Math.max(1, Math.floor(ms / 1000));
    const values = [Math.floor(seconds / 86400), Math.floor(seconds / 3600) % 24, Math.floor(seconds / 60) % 60, seconds % 60];
    const first = values.findIndex(value => value > 0);
    return units.slice(first).map((key, index) => {
        const value = values[first + index];
        if (key === units[0] && !labels[key] && (locale === "vi" || locale === "th")) {
            return value + (value === 1 ? " " : "") + (locale === "vi" ? "ngày" : "วัน");
        }
        return (labels[key] ?? key).replace(/\{\w+, number\}/, String(value));
    }).join(" ");
}

definePlugin({
    name: "ShowTimeoutDuration",
    description: "Shows how much longer a user's timeout will last, either in the timeout icon tooltip or next to it",
    authors: [Devs.Ven, Devs.Sqaaakoi],
    isVencord: true,
    tags: ["Servers", "Utility"],
    settings,

    start() {
        hydrateFromStores();
    },

    stop() {
        for (const timer of timers.values()) clearTimeout(timer);
        timers.clear();
        timeouts.clear();
    },

    renderMessageDecoration({ message, channel }) {
        const user = message.author?.id;
        const guild = message.guild_id ?? channel?.guild_id;
        if (!user || !guild) return null;
        const until = timeouts.get(`${guild}:${user}`) ?? Date.parse(message.member?.communication_disabled_until);
        const remaining = until - Date.now();
        if (!(remaining > 0)) return null;
        if (!timers.has(user)) {
            timers.set(user, setTimeout(() => {
                timers.delete(user);
                refreshMessageDecorations(user);
            }, Math.min(remaining, 1000)));
        }
        const current = equicord.userSettings.getSetting<string>("localization", "locale") ?? "en-US";
        if (locale !== current) {
            labels = equicord.userSettings.nativeLabels({ nav: [tooltip], common: units });
            locale = current;
        }
        const countdown = formatRemaining(remaining);
        return {
            type: "text",
            text: settings.store.displayStyle === DisplayStyle.Tooltip ? "" : `${countdown} timeout remaining`,
            tooltip: (labels[tooltip] ?? "{username} has $[](countdown) remaining in timeout.")
                .replace(/\{username\}|\$\[\]\(countdown\)/g, token => token === "{username}" ? message.author.username : countdown),
            color: "danger",
            size: 14,
        };
    },

    gateway: {
        ...memberEvents((guildId, members) => {
            for (const member of members) recordMember(guildId, member);
        }),
        READY({ guilds, merged_members }) {
            timeouts.clear();
            if (!Array.isArray(guilds)) return;
            for (const [index, guild] of guilds.entries()) {
                if (!guild?.id) continue;
                for (const member of guild.members ?? []) recordMember(guild.id, member);
                for (const member of merged_members?.[index] ?? []) recordMember(guild.id, member);
            }
        },
        GUILD_DELETE(g: Record<string, any>) {
            const guildId = typeof g?.id === "string" ? g.id : "";
            if (!guildId) return;
            const prefix = `${guildId}:`;
            for (const key of timeouts.keys()) {
                if (key.startsWith(prefix)) timeouts.delete(key);
            }
        },
    },
});
