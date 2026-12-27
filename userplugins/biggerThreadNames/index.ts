import definePlugin from "@utils/types";

definePlugin({
    name: "BiggerThreadNames",
    description: "Show thread names in the channel list at the same size as channel names. Windows only.",
    authors: [{ name: "Mara-Li", id: "189390243676422144" }],
    tags: ["Appearance", "Customisation", "Chat", "Servers"],
    patches: [
        {
            // The row picks text-md/medium (19) for a channel and text-sm/medium (16) for a thread:
            // setb al; lea ebx, [rax+rax*2+0x10]. Writing mov al, 1 over the setb keeps 19 for both.
            find: "sidebar-channel",
            match: { windows: "0F 92 C0 8D 5C 40 10 66 89 9F ?? ?? 00 00" },
            replace: "B0 01 90",
        },
    ],
});
