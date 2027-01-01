import { attachImage, saveBytes } from "@api/Files";
import { canvas, decode, decodeVideo, encodeGif, encodePng, text } from "@api/Images";
import { definePluginSettings, migratePluginSettings } from "@api/Settings";
import { MessageStore, SelectedChannelStore } from "@api/Stores";
import { EquicordDevs } from "@utils/constants";
import { searchGoogleFonts } from "@utils/googleFonts";
import { openModal } from "@utils/modal";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    lastWidth: {
        type: OptionType.NUMBER,
        default: 256,
        hidden: true,
        description: "",
    },
    lastHeight: {
        type: OptionType.NUMBER,
        default: 256,
        hidden: true,
        description: "",
    },
    lastCaptionMode: {
        type: OptionType.STRING,
        default: "none",
        hidden: true,
        description: "",
    },
    lastCaptionText: {
        type: OptionType.STRING,
        default: "",
        hidden: true,
        description: "",
    },
    lastCaptionSize: {
        type: OptionType.NUMBER,
        default: 40,
        hidden: true,
        description: "",
    },
    lastFontFamily: {
        type: OptionType.STRING,
        default: "Arial",
        hidden: true,
        description: "",
    },
    lastBubbleTipBase: {
        type: OptionType.NUMBER,
        default: 0.1,
        hidden: true,
        description: "",
    },
    maxWidth: {
        type: OptionType.NUMBER,
        default: 1024,
        description: "Maximum auto-fit width.",
    },
    maxHeight: {
        type: OptionType.NUMBER,
        default: 576,
        description: "Maximum auto-fit height.",
    },
});

async function previewImage(frames: Equicord.ImageFrame[], modal?: Equicord.CustomModalHandle, current?: () => boolean) {
    const frame = frames[0];
    const scale = Math.min(1, 320 / frame.width, 180 / frame.height, Math.sqrt(2500000 / (frames.length * frame.width * frame.height)));
    const width = Math.max(1, Math.round(frame.width * scale)), height = Math.max(1, Math.round(frame.height * scale));
    const resized = [];
    for (const image of frames) {
        if (image.width === width && image.height === height) resized.push(image);
        else {
            const small = await canvas(width, height, [{ image, x: 0, y: 0, width, height, smooth: true }]);
            resized.push({ ...small, delay: image.delay });
        }
    }
    if (modal && resized.length > 1) {
        const bytes = await encodeGif(resized);
        if (!current?.()) return;
        const src = modal.previewGif(bytes);
        if (src) return { type: "image" as const, src, width, height };
    }
    const png = await encodePng(resized[0]);
    let binary = "";
    for (let i = 0; i < png.length; i += 8192) binary += String.fromCharCode(...png.subarray(i, i + 8192));
    return { type: "image" as const, src: `data:image/png;base64,${btoa(binary)}`, width, height };
}

const makeGif: Equicord.NavContextMenuPatchCallback = (children, { channelId, messageId, attachmentId, emojiId, gif }) => {
    if (emojiId) return;
    const original = channelId && messageId ? MessageStore.getMessage(channelId, messageId) : undefined;
    if (!original && !gif) return;
    const message = original?.message_snapshots?.[0]?.message ?? original;
    const attachment = message?.attachments?.find((file: Record<string, string>) =>
        (!attachmentId || file.id === attachmentId) && (file.content_type
            ? /^(?:image\/(?:png|jpe?g|webp|gif)|video\/(?:mp4|webm|quicktime))(?:;|$)/i.test(file.content_type)
                || /^video\//i.test(file.content_type) && /\.gif(?:[?#]|$)/i.test(file.proxy_url || file.url)
            : /\.(png|jpe?g|webp|gif|mp4|webm|mov|m4v)$/i.test(file.filename || (file.url || file.proxy_url || "").split(/[?#]/, 1)[0])),
    );
    let url = attachment?.proxy_url ?? attachment?.url;
    if (gif) {
        const links = [gif.url, gif.video, gif.src, gif.preview].filter((link): link is string => !!link && /^https:\/\//i.test(link));
        url = links.find(link => /\.gif(?:[?#]|$)/i.test(link))
            ?? links.find(link => /\.(mp4|webm|mov|m4v|webp)(?:[?#]|$)/i.test(link))
            ?? gif.video ?? gif.src ?? gif.preview ?? gif.url;
        if (url && URL.canParse(url)) {
            const media = new URL(url);
            if (/(^|\.)tenor\.com$/i.test(media.hostname)) {
                media.pathname = media.pathname.replace(/(Po|P1)\/([^/]+)\.mp4$/, (_, key, file) =>
                    (key === "Po" ? "d" : "AM") + "/" + file + ".gif");
                url = media.href;
            } else if (/(^|\.)giphy\.com$/i.test(media.hostname)) {
                const id = media.pathname.match(/[-/]([a-z0-9]{10,})\/?$/i)?.[1];
                if (id) url = `https://i.giphy.com/${id}.gif`;
            }
        }
    }
    let video = /^video\//i.test(attachment?.content_type) || /\.(mp4|webm|mov|m4v)(?:[?#]|$)/i.test(attachment?.filename || url);
    if (!url && !attachmentId) {
        url = message?.content?.match(/\bhttps:\/\/[^\s<>]+?\.gif(?:[?#][^\s<>]*?)?(?=[.,;:!?)\]}"'»]*(?:$|[\s>]))/i)?.[0];
    }
    if (!url && !attachmentId) {
        for (const embed of message?.embeds ?? []) {
            const image = embed.image ?? embed.thumbnail;
            const still = image?.proxy_url || image?.proxyURL || image?.url;
            const clip = embed.video?.proxy_url || embed.video?.proxyURL || embed.video?.url;
            url = [embed.url, still].find(value => /\.gif(?:[?#]|$)/i.test(value)) || clip || still;
            video = !!clip && url === clip;
            if (url) break;
        }
    }
    if (!url || !/^https:\/\//i.test(url)) return;
    if (/\.gif(?:[?#]|$)/i.test(url)) video = false;
    children.push({
        id: "vc-gifmaker",
        label: gif ? "Edit GIF" : "Make GIF",
        async onClick() {
            try {
                const channel = SelectedChannelStore.getChannelId();
                const media = new URL(url);
                if (/(^|\.)discord(app)?\.(com|net|gg)$/i.test(media.hostname)) {
                    for (const key of ["format", "animated", "width", "height"]) media.searchParams.delete(key);
                }
                const response = await fetch(media.href);
                if (!response.ok) throw new Error("Could not download the media.");
                const bytes = await response.bytes();
                const frames = video ? await decodeVideo(bytes, settings.store.maxWidth, settings.store.maxHeight) : await decode(bytes);
                const source = frames[0];
                let preview = video ? (await previewImage([source]))!
                    : { type: "image" as const, src: url, width: Math.min(320, 180 * source.width / source.height), height: Math.min(180, 320 * source.height / source.width) };
                const scale = Math.min(1, settings.store.maxWidth / source.width, settings.store.maxHeight / source.height);
                let width = Math.max(1, Math.round(source.width * scale));
                let height = Math.max(1, Math.round(source.height * scale));
                let mode = settings.store.lastCaptionMode;
                let base = Math.min(80, Math.max(0, settings.store.lastBubbleTipBase * 100));
                let tipX = 30;
                let tipY = 40;
                let captionText = settings.store.lastCaptionText;
                let size = settings.store.lastCaptionSize;
                let family = settings.store.lastFontFamily;
                const systemFonts = [
                    { label: "Sans serif", value: "Arial" },
                    { label: "Serif", value: "serif" },
                    { label: "Monospace", value: "monospace" },
                ];
                let query = "";
                let results: string[] = [];
                let face: { family: string; bytes: Uint8Array; } | undefined;
                let closed = false;
                let exporting = false;
                function controls(): Equicord.UiNode {
                    const options: Equicord.UiNode[] = mode === "speechbubble" ? [
                        { type: "text", text: "Base position" },
                        { type: "slider", id: "base", action: "base", value: base, markers: [0, 20, 40, 60, 80] },
                        { type: "text", text: "Tip position" },
                        { type: "slider", id: "tip-x", action: "tip-x", value: tipX, markers: [0, 25, 50, 75, 100] },
                        { type: "text", text: "Tip height" },
                        { type: "slider", id: "tip-y", action: "tip-y", value: tipY, markers: [16, 30, 50, 75, 100] },
                    ] : mode === "caption" ? [
                        { type: "input", id: "text", value: captionText, placeholder: "Enter caption...", action: "text" },
                        { type: "row", gap: 6, children: [
                            { type: "input", id: "font-query", value: query, placeholder: "Google Fonts", action: "font-query" },
                            { type: "button", id: "search-fonts", label: "Search", action: "search-fonts" },
                        ] },
                        { type: "select", id: "font", value: family, action: "font", options: [
                            ...systemFonts,
                            ...[...new Set([family, ...results])].filter(name => !systemFonts.some(f => f.value === name))
                                .map(value => ({ label: value, value })),
                        ] },
                        { type: "text", text: "Font size" },
                        { type: "input", id: "size", value: String(size), action: "size" },
                    ] : [];
                    return {
                        type: "scroll",
                        maxHeight: 500,
                        gap: 8,
                        children: [
                            { ...preview, pointer: mode === "speechbubble" ? "drag" : undefined },
                            { type: "text", text: "Width" },
                            { type: "input", id: "width", value: String(width), action: "width" },
                            { type: "text", text: "Height" },
                            { type: "input", id: "height", value: String(height), action: "height" },
                            { type: "select", id: "mode", value: mode, action: "mode", options: [
                                { label: "None", value: "none" },
                                { label: "Caption", value: "caption" },
                                { label: "Speech bubble", value: "speechbubble" },
                            ] },
                            ...options,
                        ],
                    };
                }
                let revision = 0;
                let timer: ReturnType<typeof setTimeout>;
                function schedulePreview() {
                    return setTimeout(() => editor.onAction("preview"), 300);
                }
                const editor = {
                    title: "Make GIF",
                    body: controls(),
                    footer: [
                        { label: "Preview", action: "preview", variant: "secondary" },
                        { label: "Export", action: "export", variant: "primary" },
                        ...(channel && channel !== "0" && attachImage ? [{ label: "Add to draft", action: "attach", variant: "primary" as const }] : []),
                    ] satisfies Equicord.CustomModalFooterButton[],
                    onClose() {
                        closed = true;
                        clearTimeout(timer);
                    },
                    async onAction(action: string, value?: string) {
                        if (closed || exporting) return;
                        if (action === "font-query") {
                            query = String(value);
                            return;
                        }
                        if (action === "search-fonts") {
                            const search = query;
                            const fonts = await searchGoogleFonts(search);
                            if (closed || search !== query || mode !== "caption") return;
                            results = fonts.map(font => font.family);
                            if (search.trim() && !results.length) showToast?.("No fonts found.");
                            return modal.update({ body: controls() });
                        }
                        if (action === "width") width = Number(value);
                        if (action === "height") height = Number(value);
                        if (action === "mode") {
                            mode = value ?? "none";
                            modal.update({ body: controls() });
                        }
                        if (action === "image-pointer" && mode === "speechbubble") {
                            const [kind, x, y] = String(value).split(",");
                            if (kind !== "up" || !(Number(x) >= 0 && Number(x) <= 1 && Number(y) >= 0 && Number(y) <= 1)) return;
                            tipX = Math.round(Number(x) * 100);
                            tipY = Math.max(16, Math.round(Number(y) * 100));
                            action = "preview";
                        }
                        if (action === "base") base = Number(value);
                        if (action === "tip-x") tipX = Number(value);
                        if (action === "tip-y") tipY = Number(value);
                        if (action === "text") captionText = String(value);
                        if (action === "font") family = String(value);
                        if (action === "size") size = Number(value);
                        clearTimeout(timer);
                        const generation = ++revision;
                        function current() {
                            return !closed && generation === revision;
                        }
                        if (!["export", "preview", "attach"].includes(action)) {
                            timer = schedulePreview();
                            return;
                        }
                        const caption = mode === "caption";
                        const w = width, h = height;
                        if (![w, h].every(n => Number.isInteger(n) && n > 0 && n <= 4096))
                            return showToast?.("Enter dimensions between 1 and 4096 pixels.", "critical");
                        if (caption && captionText && (w <= 20 || !(size >= 10 && size <= 100)))
                            return showToast?.("Use a width over 20 pixels and a font size from 10 to 100.", "critical");
                        exporting = action !== "preview";
                        try {
                            settings.store.lastCaptionMode = mode;
                            settings.store.lastCaptionText = captionText;
                            if (size >= 10 && size <= 100) settings.store.lastCaptionSize = size;
                            const selected = family;
                            let fontData: Uint8Array | undefined;
                            if (caption && captionText && !systemFonts.some(font => font.value === selected)) {
                                if (face?.family !== selected) {
                                    const encoded = encodeURIComponent(selected).replace(/%20/g, "+");
                                    const css = await fetch(`https://fonts.googleapis.com/css2?family=${encoded}&display=swap`, {
                                        headers: { "User-Agent": "Mozilla/5.0 (Macintosh; U; Intel Mac OS X 10_6_8; en-us) AppleWebKit/533.21.1" },
                                    });
                                    const link = css.ok && (await css.text()).match(/url\(["']?(https:\/\/fonts\.gstatic\.com\/[^\s"')]+\.[ot]tf)["']?\)/)?.[1];
                                    if (!link) throw new Error("No compatible font file found.");
                                    const response = await fetch(link);
                                    if (!response.ok) throw new Error("Could not download the font.");
                                    const bytes = await response.bytes();
                                    if (!bytes.length || bytes.length > 4 << 20) throw new Error("Choose a font under 4 MiB.");
                                    face = { family: selected, bytes };
                                }
                                fontData = face.bytes;
                            }
                            if (!current()) return;
                            const strip = caption && captionText ? await text(w, captionText, {
                                font: selected === "serif" || selected === "monospace" ? selected : "sans-serif", fontData,
                                size, padding: 10, background: 0xffffffff,
                            }) : undefined;
                            settings.store.lastFontFamily = selected;
                            const top = strip?.height ?? 0;
                            if (h + top > 4096 || w * (h + top) * frames.length > 16777216)
                                return showToast?.("Use smaller dimensions for this animation.", "critical");
                            let bubble: Equicord.ImageFrame | undefined;
                            if (mode === "speechbubble") {
                                if (!(base >= 0 && base <= 80 && tipX >= 0 && tipX <= 100 && tipY >= 16 && tipY <= 100))
                                    return showToast?.("Choose a valid speech bubble position.", "critical");
                                settings.store.lastBubbleTipBase = base / 100;
                                const width = Math.min(w, 512), height = Math.min(h, 512);
                                const data = new Uint8Array(width * height * 4);
                                const edge = Math.max(1, Math.round(height / 160));
                                for (let y = 0; y < height * 0.15; y++) {
                                    const span = Math.sqrt(Math.max(0, 0.75 - 5 * y / height));
                                    const start = Math.max(0, Math.floor(width * (0.5 - span)));
                                    const end = width - start;
                                    data.fill(255, y * width * 4 + start * 4, (y * width + end) * 4);
                                }
                                const tip = Math.round(height * tipY / 100);
                                const start = Math.floor(height * 0.09);
                                for (let y = start; y < tip; y++) {
                                    const t = (y - start) / (tip - start);
                                    const left = Math.floor(width * (base * (1 - t) + tipX * t) / 100);
                                    const right = Math.ceil(left + width * 0.2 * (1 - t));
                                    data.fill(255, (y * width + left) * 4, (y * width + Math.min(width, right)) * 4);
                                }
                                for (let y = 0; y < height; y++) {
                                    for (let x = 0; x < width; x++) {
                                        const i = (y * width + x) * 4;
                                        if (data[i + 3] && (!data[i + 3 + width * edge * 4]
                                            || (x >= edge && !data[i + 3 - edge * 4])
                                            || (x + edge < width && !data[i + 3 + edge * 4]))) data.fill(0, i, i + 3);
                                    }
                                }
                                bubble = { width, height, data, delay: 0 };
                            }
                            const output = [];
                            for (const image of frames) {
                                if (!current()) return;
                                if (!strip && !bubble && w === image.width && h === image.height) output.push(image);
                                else {
                                    const layers = [{ image, x: 0, y: top, width: w, height: h }];
                                    if (strip) layers.push({ image: strip, x: 0, y: 0, width: w, height: top });
                                    if (bubble) layers.push({ image: bubble, x: 0, y: 0, width: w, height: h });
                                    const frame = await canvas(w, h + top, layers);
                                    frame.delay = image.delay;
                                    output.push(frame);
                                }
                            }
                            if (!current()) return;
                            if (action === "preview") {
                                const next = await previewImage(output, modal, current);
                                if (next && current()) {
                                    preview = next;
                                    modal.update({ body: controls() });
                                }
                            } else if (action === "attach") {
                                const gif = await encodeGif(output);
                                if (closed) return;
                                if (!channel || channel === "0" || SelectedChannelStore.getChannelId() !== channel)
                                    return showToast?.("Open the original channel to attach the GIF.", "critical");
                                if (!await attachImage?.(channel, gif))
                                    return showToast?.("Could not add the GIF to the draft.", "critical");
                                modal.close();
                            } else if (await saveBytes("export.gif", await encodeGif(output))) modal.close();
                        } catch (error) {
                            if (current()) showToast?.(String(error), "critical");
                        } finally {
                            if (current()) exporting = false;
                        }
                    },
                };
                const modal = openModal(editor);
                if (!closed) timer = schedulePreview();
            } catch (error) {
                showToast?.(String(error), "critical");
            }
        },
    });
};

migratePluginSettings("GifMaker", "gifMaker");
definePlugin({
    name: "GifMaker",
    description: "Create and caption GIFs from chat images and videos.",
    tags: ["Emotes", "Media"],
    authors: [EquicordDevs.Leon135, EquicordDevs.benjii],
    settings,
    contextMenus: {
        message: makeGif,
        "image-context": makeGif,
        "gif-picker": makeGif,
    },
});
