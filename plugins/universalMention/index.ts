import { definePluginSettings } from "@api/Settings";
import { EquicordDevs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    globalMention: {
        type: OptionType.BOOLEAN,
        description: "Mention users from any server, not just the current one",
        default: false,
        restartNeeded: true,
    },
    onlyDMUsers: {
        type: OptionType.BOOLEAN,
        description: "Only show users you've had DMs with",
        default: false,
        restartNeeded: true,
    },
    globalMentionWarning: {
        type: OptionType.COMPONENT,
        render(): Equicord.UiNode {
            return { type: "notice", color: "warn", text: "Using Global Mention can cause performance issues and show an absurd amount of users in the autocomplete." };
        },
    },
});

definePlugin({
    name: "UniversalMention",
    description: "Mention any user, regardless of channel access.",
    authors: [EquicordDevs.justjxke],
    tags: ["Chat", "Servers", "Utility"],
    settings,
});
