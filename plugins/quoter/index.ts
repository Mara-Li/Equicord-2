import { attachImage } from "@api/Files";
import { canvas, decode, text } from "@api/Images";
import { definePluginSettings } from "@api/Settings";
import { Devs, EquicordDevs } from "@utils/constants";
import { RestAPI } from "@api/RestAPI";
import { MessageStore, UserStore } from "@api/Stores";
import { loadGoogleFont } from "@utils/googleFonts";
import { grayscale, imageEditor } from "@utils/imageEditor";
import definePlugin, { OptionType } from "@utils/types";

import { destinations } from "./destinations";

const rounded = "M PLUS Rounded 1c";
const settings = definePluginSettings({
    quoteFont: {
        type: OptionType.SELECT,
        description: "Font for quote text. The author and username use M PLUS Rounded 1c.",
        options: [
            { label: rounded, value: rounded, default: true },
            { label: "Open Sans", value: "Open Sans" },
            { label: "Momo Signature", value: "Momo Signature" },
            { label: "Lora", value: "Lora" },
            { label: "Merriweather", value: "Merriweather" },
        ],
    },
    watermark: {
        type: OptionType.STRING,
        description: "Custom watermark text (max 32 characters)",
        default: "Made with Equicord",
    },
    grayscale: {
        type: OptionType.BOOLEAN,
        description: "Enable grayscale by default",
        default: true,
        hidden: true,
    },
    showWatermark: {
        type: OptionType.BOOLEAN,
        description: "Show watermark by default",
        default: false,
        hidden: true,
    },
    saveAsGif: {
        type: OptionType.BOOLEAN,
        description: "Save as GIF by default",
        default: false,
        hidden: true,
    },
});

const editor = imageEditor();
const fonts = new Map<string, Promise<Uint8Array | undefined>>();

function quoteFont(family: string) {
    let face = fonts.get(family);
    if (!face) {
        const weight = family === "Lora" || family === "Momo Signature" ? undefined : 300;
        face = loadGoogleFont(family, weight).catch(() => {
            fonts.delete(family);
            return undefined;
        });
        fonts.set(family, face);
    }
    return face;
}

interface Author {
    id: string;
    username: string;
    global_name?: string;
    avatar?: string;
    discriminator?: string;
}

async function portrait(author: Author) {
    const index = Number(author.discriminator) ? Number(author.discriminator) % 5 : Number((BigInt(author.id) >> 22n) % 6n);
    const path = author.avatar ? "avatars/" + author.id + "/" + author.avatar + ".png?size=512" : "embed/avatars/" + index + ".png";
    const response = await fetch("https://cdn.discordapp.com/" + path);
    if (!response.ok) throw new Error("Could not load the author's avatar.");
    const [image] = await decode(await response.bytes());
    if (!image) throw new Error("Invalid avatar.");
    for (let y = 0; y < image.height; y++) {
        for (let x = Math.floor(image.width / 3); x < image.width; x++) {
            const alpha = (y * image.width + x) * 4 + 3;
            image.data[alpha] *= Math.min(1, (1 - x / image.width) * 1.5);
        }
    }
    return image;
}

const customEmoji = /<a?:(\w{1,64}):(\d{17,22})>/g;

const emojiToken = /(<a?:\w{1,64}:\d{17,22}>|\p{Regional_Indicator}{2}|[#*0-9]\uFE0F?\u20E3|(?:\p{Emoji_Presentation}|\p{Extended_Pictographic}\uFE0F)[\uFE0F\p{Emoji_Modifier}]*(?:\u200D\p{Extended_Pictographic}[\uFE0F\p{Emoji_Modifier}]*)*(?:[\u{E0020}-\u{E007E}]+\u{E007F})?)/gu;
const emojiArt = "https://cdn.jsdelivr.net/gh/jdecked/twemoji@v16.0.1/assets/72x72/";

function emojiUrl(token: string) {
    const id = /^<a?:\w+:(\d+)>$/.exec(token)?.[1];
    if (id) return "https://cdn.discordapp.com/emojis/" + id + ".png?size=96";
    const codepoints = Array.from(token.includes("\u200D") ? token : token.replaceAll("\uFE0F", ""));
    return emojiArt + codepoints.map(char => char.codePointAt(0)!.toString(16)).join("-") + ".png";
}

async function quoteWords(tokens: string[], face: { font: "serif" | "sans-serif"; fontData?: Uint8Array; }, size: number, emojiFrames: Map<string, Promise<Equicord.ImageFrame | undefined>>) {
    if (!tokens.some(token => emojiFrames.has(token))) return text(520, tokens.join(""), { ...face, size, padding: 0, color: 0xffffffff });
    const rows: { width: number; layers: { image: Equicord.ImageFrame; x: number; y: number; width: number; height: number; }[]; }[] = [];
    let row: typeof rows[number] = { width: 0, layers: [] };
    const lineHeight = Math.ceil(size * 1.35);
    let gap = 0;
    const next = () => {
        rows.push(row);
        row = { width: 0, layers: [] };
        gap = 0;
    };
    for (const token of tokens) {
        if (token === "\n") { next(); continue; }
        if (!token.trim()) { gap = row.width ? Math.round(size * 0.27) : 0; continue; }
        const image = await emojiFrames.get(token);
        let frame = image;
        let width = size;
        let height = size;
        if (!frame) {
            const rendered = await text(520, token.replace(customEmoji, ":$1:"), { ...face, size, padding: 0, color: 0xffffffff });
            let left = rendered.width;
            let right = 0;
            for (let i = 3; i < rendered.data.length; i += 4) {
                if (!rendered.data[i]) continue;
                const x = (i >> 2) % rendered.width;
                left = Math.min(left, x);
                right = Math.max(right, x + 1);
            }
            width = right - left;
            height = rendered.height;
            if (width <= 0) continue;
            const data = new Uint8Array(width * height * 4);
            for (let y = 0; y < height; y++) {
                const start = (y * rendered.width + left) * 4;
                data.set(rendered.data.subarray(start, start + width * 4), y * width * 4);
            }
            frame = { ...rendered, width, data };
        }
        if (row.width && row.width + gap + width > 520) next();
        row.layers.push({ image: frame, x: row.width + gap, y: Math.round((lineHeight - height) / 2), width, height });
        row.width += gap + width;
        gap = 0;
    }
    next();
    return canvas(520, rows.length * lineHeight, rows.flatMap(({ width, layers }, i) => layers.map(layer => ({
        ...layer, x: layer.x + Math.round((520 - width) / 2), y: layer.y + i * lineHeight,
    }))));
}

async function sendQuote(channelId: string, filename: string, bytes: Uint8Array, active: () => boolean) {
    function checkChannel() {
        if (!active()) throw new Error("The selected channel is no longer available for attachments.");
    }
    checkChannel();
    const { body } = await RestAPI.post<{ attachments: { upload_url: string; upload_filename: string }[] }>({
        url: "/channels/" + channelId + "/attachments",
        body: { files: [{ id: "0", filename, file_size: bytes.byteLength, is_clip: false }] },
    });
    checkChannel();
    const slot = body.attachments[0];
    if (!slot?.upload_url || !slot.upload_filename) throw new Error("Cannot attach this quote.");
    const upload = await fetch(slot.upload_url, { method: "PUT", body: bytes });
    if (!upload.ok) throw new Error("Could not upload this quote.");
    checkChannel();
    await RestAPI.post({
        url: "/channels/" + channelId + "/messages",
        body: { content: "", attachments: [{ id: "0", filename, uploaded_filename: slot.upload_filename }] },
    });
}

function quote(content: string, author: Author, channelId: string) {
    const filename = (content.split(" ").slice(0, 6).join(" ").slice(0, 10) + " - " + author.username)
        .replace(/[\\/:*?"<>|\x00-\x1f]/g, "_").trim();
    const quoteText = content.replace(/<@!?(\d+)>/g, (token, id) => {
        const user = UserStore.getUser(id);
        return user?.username ? "@" + user.username : token;
    });
    const emojiFrames = new Map<string, Promise<Equicord.ImageFrame | undefined>>();
    const sections: string[][] = [[]];
    let length = 0;
    let breaks = 0;
    for (const [i, part] of quoteText.split(emojiToken).entries()) {
        for (const token of i % 2 ? [part] : part.match(/\n|[^\S\n]{1,320}|\S{1,320}/gu) ?? []) {
            if (length + token.length > 640 || sections.at(-1)!.length >= 100 || breaks >= 36) {
                sections.push([]);
                length = breaks = 0;
            }
            sections.at(-1)!.push(token);
            length += token.length;
            if (token === "\n") breaks++;
        }
    }
    let picker: ReturnType<typeof destinations> | undefined;
    let avatar: Equicord.ImageFrame | undefined;
    let gray: Equicord.ImageFrame | undefined;
    const background = { width: 1, height: 1, delay: 0, data: new Uint8Array([0, 0, 0, 255]) };
    let watermark = settings.store.watermark.slice(0, 32);
    editor.open({
        title: "Catch Them In 4K.",
        size: "md",
        filename, channelId,
        destinationAction(action, value, redraw) {
            if (action === "send") picker = destinations(channelId, redraw);
            else if (action === "cancel") picker?.close();
            else picker?.change(action, value);
        },
        async send(name, bytes, active) {
            const id = picker?.target()?.id;
            if (!id) throw new Error("Choose a channel where you can attach files.");
            await sendQuote(id, name, bytes, () => active() && picker?.target()?.id === id);
        },
        layout(preview, disabled, confirming) {
            const button = (action: string, label: string, unavailable = false): Equicord.UiNode => ({
                type: "stack", width: 1, flexGrow: 1, children: [{
                    type: "button", id: action, action, label, disabled: disabled || unavailable, variant: action === "cancel" ? "secondary" : "primary",
                }],
            });
            const image: Equicord.UiNode = preview.type === "image"
                ? { type: "image", src: preview.src, height: 215, radius: 20 }
                : { type: "stack", height: 215, justify: "center", children: [preview] };
            if (confirming && picker) {
                const searching = picker.searching();
                return {
                    type: "stack", width: 430, gap: 10, children: [
                        ...(searching ? [] : [image]),
                        ...picker.render(),
                        { type: "row", gap: 8, children: [
                            button("cancel", "Cancel"),
                            button("confirm", "Send", !picker.target()),
                        ] },
                    ],
                };
            }
            return {
                type: "stack", width: 430, gap: 0, children: [
                    image,
                    { type: "stack", gap: 0, paddingY: 12, children: this.controls() },
                    { type: "stack", height: 30, children: [] },
                    { type: "row", gap: 8, children: [
                        button("save", "Export"),
                        ...(attachImage ? [button("attach", "Add to draft")] : []),
                        button("send", "Send"),
                    ] },
                ],
            };
        },
        gif: () => settings.store.saveAsGif,
        controls() {
            const fields: Equicord.UiNode[] = [
                { type: "switch", id: "gray", action: "gray", label: "Grayscale", value: settings.store.grayscale },
                { type: "switch", id: "gif", action: "gif", label: "Save as GIF", description: "Saves/Sends the image as a GIF instead of a PNG", value: settings.store.saveAsGif },
                { type: "switch", id: "mark", action: "mark", label: "Show Watermark", value: settings.store.showWatermark },
            ];
            if (settings.store.showWatermark) fields.push({
                type: "input", id: "watermark", action: "watermark", value: watermark, placeholder: "Watermark text (max 32 characters)",
            });
            return fields.flatMap((field, i): Equicord.UiNode[] => {
                if (field.type !== "switch") return [field];
                const row: Equicord.UiNode = { type: "stack", paddingY: 8.5, children: [field] };
                return i === 2 && settings.store.showWatermark ? [row] : [row, { type: "divider" }];
            });
        },
        change(action, value) {
            if (action === "gray") settings.store.grayscale = value === "true";
            if (action === "gif") settings.store.saveAsGif = value === "true";
            if (action === "mark") settings.store.showWatermark = value === "true";
            if (action === "watermark") watermark = (value ?? "").slice(0, 32);
        },
        async render() {
            avatar ??= await portrait(author);
            const face = settings.store.grayscale ? (gray ??= grayscale(avatar)) : avatar;
            const family = settings.store.quoteFont;
            const [fontData, creditFont] = await Promise.all([quoteFont(family), quoteFont(rounded)]);
            const font: "serif" | "sans-serif" = ["Lora", "Merriweather"].includes(family) ? "serif" : "sans-serif";
            if (!emojiFrames.size) {
                for (const [token] of quoteText.matchAll(emojiToken)) {
                    if (emojiFrames.has(token)) continue;
                    if (emojiFrames.size >= 30) break;
                    emojiFrames.set(token, fetch(emojiUrl(token))
                        .then(async response => response.ok ? (await decode(await response.bytes()))[0] : undefined)
                        .catch(() => undefined));
                }
            }
            let size = sections.length === 1 ? 42 : 18;
            const parts = [];
            for (const tokens of sections) {
                let frame = await quoteWords(tokens, { font, fontData }, size, emojiFrames);
                while (size > 18 && frame.height > 390) {
                    size -= 2;
                    frame = await quoteWords(tokens, { font, fontData }, size, emojiFrames);
                }
                parts.push(frame);
            }
            const credit = await text(520, "- " + (author.global_name || author.username), {
                fontData: creditFont, italic: true, size: Math.max(22, Math.round(size * 0.6)), padding: 0, color: 0xffffffff,
            });
            const username = await text(520, "@" + author.username, {
                fontData: creditFont, size: Math.max(18, Math.round(size * 0.45)), padding: 0, color: 0x888888ff,
            });
            const total = parts.reduce((sum, part) => sum + part.height, 0);
            const scale = Math.min(1, 390 / total);
            const height = Math.round(total * scale);
            const width = Math.max(1, Math.round(520 * scale));
            const y = Math.round((600 - height - credit.height - username.height - 38) / 2);
            const layers = [
                { image: background, x: 0, y: 0, width: 1200, height: 600 },
                { image: face, x: 0, y: 0, width: 600, height: 600 },
                { image: credit, x: 640, y: y + height + 32, width: 520, height: credit.height },
                { image: username, x: 640, y: y + height + 38 + credit.height, width: 520, height: username.height },
            ];
            let offset = 0;
            for (const image of parts) {
                const top = Math.round(offset * scale);
                offset += image.height;
                const h = Math.max(1, Math.round(offset * scale) - top);
                const strip = parts.length === 1 ? image : await canvas(width, h, [{ image, x: 0, y: 0, width, height: h, smooth: true }]);
                layers.push({ image: strip, x: 900 - Math.round(width / 2), y: y + top, width, height: h });
            }
            if (settings.store.showWatermark && watermark) {
                const mark = await text(620, watermark, { fontData: creditFont, size: 18, color: 0x888888ff });
                // Text frames are centered. Align the last visible pixel to the right inset.
                let right = 0;
                for (let i = 3; i < mark.data.length; i += 4) {
                    if (mark.data[i]) right = Math.max(right, (i >> 2) % mark.width + 1);
                }
                layers.push({ image: mark, x: 1180 - right, y: 580 - mark.height, width: mark.width, height: mark.height });
            }
            return canvas(1200, 600, layers);
        },
    });
}

definePlugin({
    name: "Quoter",
    description: "Adds the ability to create an inspirational quote image from a message.",
    tags: ["Chat"],
    authors: [Devs.Samwich, Devs.thororen, EquicordDevs.neoarz, Devs.prism],
    settings,
    contextMenus: {
        message(children, { channelId, messageId }) {
            if (!channelId || !messageId) return;
            const message = MessageStore.getMessage(channelId, messageId);
            if (!message?.content?.trim() || !message.author?.id) return;
            children.push({
                id: "vc-quote", label: "Quote", icon: "icons/Quote.svg",
                onClick: () => quote(message.content, message.author, channelId),
            });
        },
    },
    stop() {
        editor.close();
        fonts.clear();
    },
});
