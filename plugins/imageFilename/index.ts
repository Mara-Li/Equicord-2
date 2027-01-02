import { definePluginSettings } from "@api/Settings";
import { MessageStore, SelectedChannelStore } from "@api/Stores";
import { copyToClipboard } from "@utils/clipboard";
import { Devs } from "@utils/constants";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    showFullUrl: {
        description: "Show the full URL of the image instead of just the file name. Always enabled for GIFs because they usually have no meaningful file name",
        type: OptionType.BOOLEAN,
        default: false,
    },
});

const gifHost = /(?:^|\.)(?:tenor|giphy|imgur)\.com$/i;

function imageTitle(src?: string, filename?: string) {
    if (typeof src !== "string" || !src) return;
    try {
        const url = new URL(src);
        if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) return;
        const path = decodeURIComponent(url.pathname.slice(url.pathname.lastIndexOf("/") + 1));
        if (path.startsWith("SPOILER_") || filename?.startsWith("SPOILER_")) return;
        const name = filename || path;
        const gif = gifHost.test(url.hostname);
        if (!gif && !/\.(?:png|jpe?g|gif|webp|avif)$/i.test(name)) return;
        return gif || settings.store.showFullUrl ? src : name;
    } catch {
        return;
    }
}

function mediaSource(message: Record<string, any>) {
    return message.message_snapshots?.[0]?.message ?? message;
}

function imageTitles(message: Record<string, any>, mediaTooltips?: Record<string, string>) {
    const images = new Map<string, string>();
    for (const file of message.attachments ?? []) {
        if (file.spoiler) continue;
        const src = file.url ?? file.proxy_url;
        const title = imageTitle(src, file.filename);
        if (!title) continue;
        images.set(src, title);
        if (mediaTooltips && /^\d+$/.test(file.id)) mediaTooltips[file.id] = title;
    }
    if (message.content?.includes("||")) return images;
    for (const embed of message.embeds ?? []) {
        if (embed.spoiler) continue;
        const link = imageTitle(embed.url);
        if (link && gifHost.test(new URL(embed.url).hostname)) {
            images.set(embed.url, link);
            continue;
        }
        const imagesInEmbed = Array.isArray(embed.images) && embed.images.length ? embed.images : [embed.image];
        for (const media of [...imagesInEmbed, embed.thumbnail]) {
            if (media?.spoiler) continue;
            const src = media?.url ?? media?.proxy_url;
            const title = imageTitle(src);
            if (title) images.set(src, title);
        }
        if (link && !embed.images?.length && !embed.image && !embed.thumbnail) images.set(embed.url, link);
    }
    return images;
}

definePlugin({
    name: "ImageFilename",
    description: "Show image filenames and GIF links on hover.",
    tags: ["Media", "Utility"],
    authors: [Devs.Ven],
    isVencord: true,
    settings,

    contextMenus: {
        "image-context"(children, { channelId, attachmentId }) {
            const channel = channelId || SelectedChannelStore.getChannelId();
            if (!channel || !attachmentId) return;
            for (const message of MessageStore.getMessages(channel)) {
                const file = mediaSource(message).attachments?.find((item: { id: string; }) => item.id === attachmentId);
                if (!file || file.spoiler) continue;
                const label = imageTitle(file.url ?? file.proxy_url, file.filename);
                if (!label) return;
                children.push([{
                    id: "image-filename", label, icon: "icons/Copy.svg",
                    onClick() {
                        if (copyToClipboard?.(label)) showToast?.("Copied", "success");
                    },
                }]);
                return;
            }
        },
    },

    messagePopoverButton: {
        icon: "icons/Image.svg",
        render(message) {
            const msg = message.attachments || message.embeds || message.message_snapshots ? message : MessageStore.getMessage(message.channel_id, message.id);
            if (!msg) return null;
            const titles = new Set(imageTitles(mediaSource(msg)).values());
            if (!titles.size) return null;
            const label = [...titles].join("\n");
            return {
                label,
                icon: "icons/Image.svg",
                onClick() {
                    if (copyToClipboard?.(label)) showToast?.("Copied", "success");
                },
            };
        },
    },

    renderMessageAccessory({ message }) {
        if (!message) return null;
        const mediaTooltips: Record<string, string> = {};
        const source = mediaSource(message);
        const images = imageTitles(source, mediaTooltips);
        if (!images.size) return null;
        if (!source.attachments?.length && source.embeds?.length === 1 && !source.embeds[0]?.images?.length && images.size === 1)
            mediaTooltips.embed = images.values().next().value!;
        return {
            type: "row", gap: 6, wrap: true, mediaTooltips,
            children: [...images.values()].slice(0, 10).map((tooltip, i): Equicord.UiNode => ({
                type: "text", color: "muted", text: images.size === 1 ? "Image" : "Image " + (i + 1), tooltip,
            })),
        };
    },
});
