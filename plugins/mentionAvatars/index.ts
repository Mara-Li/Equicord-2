import { refreshMessageAccessories, removeMessageAccessory } from "@api/MessageAccessories";
import { isPluginEnabled } from "@api/PluginManager";
import { definePluginSettings, Settings } from "@api/Settings";
import { Devs } from "@utils/constants";
import { memberRoleEvents, memberRoles } from "@utils/memberRoles";
import { addMentionAccessory } from "@utils/mentionAccessory";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    showAtSymbol: {
        displayName: "Show @ Symbol",
        type: OptionType.BOOLEAN,
        description: "Show the @ symbol on user mentions.",
        default: true,
        onChange: () => refreshMessageAccessories(),
    },
});

definePlugin({
    name: "MentionAvatars",
    description: "Shows avatars and role icons for mentions.",
    tags: ["Appearance", "Customisation"],
    authors: [Devs.Ven, Devs.SerStars],
    isVencord: true,
    settings,
    gateway: memberRoleEvents(() => {
        if (isPluginEnabled("RoleColorEverywhere") && Settings.plugins.RoleColorEverywhere?.chatMentions !== false)
            refreshMessageAccessories();
    }, refreshMessageAccessories),

    start() {
        addMentionAccessory("MentionAvatars");
    },

    stop() {
        memberRoles.clear();
        removeMessageAccessory("MentionAvatars");
    },
});
