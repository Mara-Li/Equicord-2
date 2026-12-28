import { definePluginSettings } from "@api/Settings";
import definePlugin, { OptionType } from "@utils/types";

// The size itself is applied by patches/thread_names.rs in the loader.
const settings = definePluginSettings({
    size: {
        type: OptionType.SELECT,
        description: "Size of the thread names. Discord uses 14 for threads and 16 for channels.",
        displayName: "Size",
        options: [
            { label: "16 px, like channels", value: 16, default: true },
            { label: "18 px", value: 18 },
            { label: "20 px", value: 20 },
            { label: "24 px", value: 24 },
        ],
    },
});

definePlugin({
    name: "BiggerThreadNames",
    description: "Make thread names bigger in the channel list. Windows only.",
    authors: [{ name: "Mara-Li", id: "189390243676422144" }],
    tags: ["Appearance", "Customisation", "Chat", "Servers"],
    settings,
});
