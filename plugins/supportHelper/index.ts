import { addMessageAccessory, removeMessageAccessory } from "@api/MessageAccessories";
import { isPluginEnabled, plugins } from "@api/PluginManager";
import { RestAPI } from "@api/RestAPI";
import { Settings } from "@api/Settings";
import { ChannelStore, GuildStore, MessageStore, PermissionStore, UserStore } from "@api/Stores";
import { getUserSettingLazy } from "@api/UserSettings";
import { Devs, EquicordDevs, PermissionsBits } from "@utils/constants";
import { log } from "@utils/Logger";
import { showAlert } from "@utils/modal";
import { getDebugInfo, showToast } from "@utils/native";
import { GUILD_ID, HELPER_ROLE_ID, SUPPORT_CHANNEL_ID, supportEvents, supportMember, supportRoles } from "@utils/supportRoles";
import definePlugin from "@utils/types";

const ShowCurrentGame = getUserSettingLazy<boolean>("status", "showCurrentGame")!;
const ShowEmbeds = getUserSettingLazy<boolean>("textAndImages", "renderEmbeds")!;
const PLATFORM_NAMES: Record<string, string> = { windows: "Windows", linux: "Linux", macos: "MacOS" };

function isAnyPluginDev(id: string | undefined) {
    return !!id && [...Object.values(Devs), ...Object.values(EquicordDevs)].some(dev => dev.id === id);
}

function canUseCommands(ctx: Equicord.CommandContext) {
    return isAnyPluginDev(UserStore.getCurrentUser()?.id) || ctx.guild?.id === GUILD_ID;
}

function isSupportRequest(message: Record<string, any> | undefined) {
    if (message?.channel_id !== SUPPORT_CHANNEL_ID || message.vencordEmbeddedBy || !message.author?.id) return false;
    if (!message.content?.includes("/equicord-debug") && !message.content?.includes("/equicord-plugins")) return false;
    const channel = ChannelStore.getChannel(SUPPORT_CHANNEL_ID);
    if (channel?.guild_id !== GUILD_ID || !PermissionStore.can(PermissionsBits.SEND_MESSAGES, channel)) return false;
    const current = supportMember(message.author.id);
    current.rendered = true;
    if (current.helper !== undefined) return current.helper;
    const member = GuildStore.getGuild(GUILD_ID)?.members?.find(
        (m: { user?: { id: string }; user_id?: string }) => (m.user?.id ?? m.user_id) === message.author.id,
    );
    return (member?.roles ?? message.member?.roles)?.includes(HELPER_ROLE_ID) === true;
}

function generateDebugInfoMessage() {
    const debug = getDebugInfo?.();
    const hash = debug?.gitHash;
    const built = (debug?.buildTimestamp ?? 0) * 1000;
    const version = [`v${debug?.equicordVersion ?? "unknown"}`];
    if (hash) version.push(`[${hash.slice(0, 7)}](<https://github.com/Equicord/Equicord-2/commit/${hash}>)`);
    if (built > 0 && built <= 8.64e15) version.push(new Date(built).toISOString().slice(0, 10));

    const info = {
        Equicord: version.join(" • "),
        Client: ["Discord Phoenix", debug?.buildChannel, debug?.clientVersion, debug?.buildId].filter(Boolean).join(" "),
        Platform: `${PLATFORM_NAMES[debug?.os ?? ""] ?? debug?.os ?? "Unknown"} (${debug?.arch ?? "unknown"})`,
    };

    const potentiallyProblematicPlugins = [
        "NoRPC", "NoProfileThemes", "NoMosaic", "NoRoleHeaders", "NoSystemBadge",
        "AlwaysAnimate", "ClientTheme", "Ingtoninator", "NeverPausePreviews",
        "IdleAutoRestart",
    ].filter(isPluginEnabled).sort();

    if (isPluginEnabled("CustomIdle") && Settings.plugins.CustomIdle?.idleTimeout === 0) {
        potentiallyProblematicPlugins.push("CustomIdle");
    }

    const potentiallyProblematicPluginsNote = "-# Note: These plugins might not be the cause of your problem. They are simply plugins that cause common issues.";

    const commonIssues = {
        "Activity Sharing Disabled": ShowCurrentGame.getSetting() === false,
        "Link Embeds Disabled": ShowEmbeds.getSetting() === false,
        "Equicord Debug Build": debug?.debugBuild,
        "Build Over Two Weeks Old": built > 0 && Date.now() - built > 14 * 86400000,
        "Has UserPlugins": !!debug?.userplugins.length,
        [`Potentially Problematic Plugins: ${potentiallyProblematicPlugins.join(", ")}\n${potentiallyProblematicPluginsNote}`]: potentiallyProblematicPlugins.length,
    };

    let content = `>>> ${Object.entries(info).map(([k, v]) => `**${k}**: ${v}`).join("\n")}`;
    content += "\n" + Object.entries(commonIssues)
        .filter(([, v]) => v).map(([k]) => `⚠️ ${k}`)
        .join("\n");

    return content.trim();
}

async function uploadPluginListFile(channelId: string, fileContent: string, filename: string) {
    const bytes = new TextEncoder().encode(fileContent);
    const { body } = await RestAPI.post({
        url: `/channels/${channelId}/attachments`,
        body: { files: [{ id: "0", filename, file_size: bytes.byteLength }] },
    });
    const attachment = body.attachments[0];

    const put = await fetch(attachment.upload_url, { method: "PUT", headers: { "Content-Type": "text/plain" }, body: bytes });
    if (!put.ok) throw new Error(`Upload failed with status ${put.status}`);

    await RestAPI.post({
        url: `/channels/${channelId}/messages`,
        body: {
            flags: 0,
            channel_id: channelId,
            content: `⚠️ Plugin list attached as file due to high plugin count (${fileContent.split("\n").filter(l => l.startsWith("  -")).length} plugins enabled)`,
            nonce: String((BigInt(Date.now() - 1420070400000) << 22n)),
            sticker_ids: [],
            type: 0,
            attachments: [{
                id: "0",
                filename,
                uploaded_filename: attachment.upload_filename,
            }],
        },
    });
}

function generatePluginList() {
    const userPlugins = new Set(getDebugInfo?.()?.userplugins);

    const enabledPlugins = Object.keys(plugins)
        .filter(p => isPluginEnabled(p) && !p.endsWith("API") && !plugins[p].required);

    const enabledStockPlugins = enabledPlugins.filter(p => !userPlugins.has(p)).sort();
    const enabledUserPlugins = enabledPlugins.filter(p => userPlugins.has(p)).sort();

    const user = UserStore.getCurrentUser();

    if (enabledPlugins.length > 100 && !isAnyPluginDev(user?.id)) {
        showAlert(
            "Warning: High Plugin Count",
            "You have more than 100 plugins enabled.\n\nDue to the sheer amount of plugins, you may not receive support.\n\nYour issue is likely caused by plugin conflicts.\n\nPlease consider disabling some plugins to troubleshoot.\n\nYour plugin list will be sent as a text file.",
        );

        const fileContent = [
            `Enabled Stock Plugins (${enabledStockPlugins.length}):`,
            ...enabledStockPlugins.map(p => `  - ${p}`),
            "",
        ];

        if (enabledUserPlugins.length) {
            fileContent.push(
                `Enabled User Plugins (${enabledUserPlugins.length}):`,
                ...enabledUserPlugins.map(p => `  - ${p}`),
                "",
            );
        }

        fileContent.push(
            "---",
            `Total Enabled Plugins: ${enabledPlugins.length}`,
            "Warning: Due to the high number of enabled plugins, support may be limited.",
        );

        return {
            uploadFile: true,
            fileContent: fileContent.join("\n"),
            filename: `${user?.username}-plugins.txt`,
        };
    }

    let content = `**Enabled Plugins (${enabledStockPlugins.length}):**\n\`\`\`\n${enabledStockPlugins.join(", ")}\n\`\`\``;

    if (enabledUserPlugins.length) {
        content += `**Enabled UserPlugins (${enabledUserPlugins.length}):**\n\`\`\`\n${enabledUserPlugins.join(", ")}\n\`\`\``;
    }

    return content;
}

definePlugin({
    name: "SupportHelper",
    required: true,
    description: "Helps us provide support to you",
    authors: [Devs.Ven],
    tags: ["Utility"],

    start() {
        addMessageAccessory("SupportHelper", ({ message }) => {
            if (!isSupportRequest(message)) return null;
            return {
                type: "row", gap: 8,
                children: [
                    { type: "button", id: "vc-dbg", label: "Run /equicord-debug", variant: "secondary", action: "debug" },
                    { type: "button", id: "vc-plg-list", label: "Run /equicord-plugins", variant: "secondary", action: "plugins" },
                ],
            };
        }, undefined, async ({ action, channelId, messageId }) => {
            if (channelId !== SUPPORT_CHANNEL_ID || !messageId || (action !== "debug" && action !== "plugins")) return;
            if (!isSupportRequest(MessageStore.getMessage(channelId, messageId))) return;
            const result = action === "debug" ? generateDebugInfoMessage() : generatePluginList();
            if (typeof result === "string") {
                await RestAPI.post({ url: `/channels/${channelId}/messages`, body: { content: result } });
                return;
            }
            try {
                await uploadPluginListFile(channelId, result.fileContent, result.filename);
                showToast?.("Plugin list uploaded successfully!", "success");
            } catch (e) {
                log.error("Failed to upload plugin list:", e);
                showToast?.("Failed to upload plugin list", "critical");
            }
        });
    },

    stop() {
        supportRoles.clear();
        removeMessageAccessory("SupportHelper");
    },

    gateway: {
        ...supportEvents,
        READY() {
            supportRoles.clear();
        },
    },

    commands: [
        {
            name: "equicord-debug",
            description: "Send Equicord debug info",
            predicate: canUseCommands,
            execute: () => ({ content: generateDebugInfoMessage() }),
        },
        {
            name: "equicord-plugins",
            description: "Send Equicord plugin list",
            predicate: canUseCommands,
            execute: async (_, ctx) => {
                const pluginList = generatePluginList();

                if (typeof pluginList === "string") {
                    return { content: pluginList };
                }
                try {
                    await uploadPluginListFile(ctx.channel.id, pluginList.fileContent, pluginList.filename);
                    return;
                } catch (e) {
                    log.error("Failed to upload plugin list:", e);
                    return { content: "Failed to upload plugin list file. Please try again." };
                }
            },
        },
    ],
});
