import { refreshMessageAccessories } from "@api/MessageAccessories";
import { definePluginSettings } from "@api/Settings";
import { EquicordDevs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const examples = ["<~left and right~>", "^~up and down~^", ")~in a circle~("];

const settings = definePluginSettings({
    intensity: {
        type: OptionType.SLIDER,
        description: "Animation intensity in px",
        markers: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        default: 4,
        onChange() {
            refreshMessageAccessories();
        },
    },
});

definePlugin({
    name: "WigglyText",
    description: "Adds a new markdown formatting that makes text wiggly.",
    tags: ["Appearance", "Customisation", "Fun"],
    authors: [EquicordDevs.nexpid],
    settings,
    settingsAboutComponent: () => ({
        type: "stack",
        gap: 4,
        children: [
            { type: "text", text: "You can make text wiggle with the following" },
            ...examples.map((text): Equicord.UiNode => ({
                type: "row",
                gap: 6,
                wrap: true,
                children: [
                    { type: "text", text: "•" },
                    { type: "markdown", text },
                    { type: "text", text: "by typing" },
                    { type: "code", text },
                ],
            })),
        ],
    }),

    start() {
        refreshMessageAccessories();
    },

    stop() {
        refreshMessageAccessories();
    },
});
