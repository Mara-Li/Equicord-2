import { addMessageAccessory, removeMessageAccessory } from "@api/MessageAccessories";
import { EquicordDevs } from "@utils/constants";
import { openExternal } from "@utils/native";
import definePlugin from "@utils/types";

definePlugin({
    name: "TidalEmbeds",
    description: "Embeds TIDAL songs to make them playable in Discord.",
    authors: [EquicordDevs.vmohammad],
    tags: ["Appearance", "Chat", "Media"],

    start() {
        addMessageAccessory("TidalEmbeds", ({ message }) => {
            if (!Array.isArray(message.embeds)) return null;
            const embed = message.embeds.find((item: { url?: string; }) =>
                typeof item?.url === "string" && /^https:\/\/tidal\.com\/(?:browse\/)?(?:album|track)/.test(item.url));
            const match = embed?.url.match(/\/(album|track)\/(\d+)/);
            if (!match) return null;
            return {
                type: "button",
                id: "play",
                label: embed.title ? `Play on TIDAL: ${embed.title}` : "Play on TIDAL",
                icon: match[1] === "album" ? "icons/MusicAlbum.svg" : "icons/Music.svg",
                color: "brand",
                action: `https://embed.tidal.com/${match[1]}s/${match[2]}?disableAnalytics=true`,
            };
        }, undefined, event => {
            if (event.action && /^https:\/\/embed\.tidal\.com\/(?:albums|tracks)\/\d+\?disableAnalytics=true$/.test(event.action)) {
                openExternal?.(event.action);
            }
        });
    },

    stop() {
        removeMessageAccessory("TidalEmbeds");
    },
});
