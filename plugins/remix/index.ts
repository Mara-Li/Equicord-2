import { findGroupChildrenByChildId, type NavContextMenuPatchCallback } from "@api/ContextMenu";
import { pickFiles } from "@api/Files";
import { canvas, decode, text } from "@api/Images";
import { MessageStore, SelectedChannelStore } from "@api/Stores";
import { EquicordDevs } from "@utils/constants";
import { imageActions } from "@utils/imageActions";
import { editorButton, imageEditor } from "@utils/imageEditor";
import { showToast } from "@utils/native";
import definePlugin from "@utils/types";

const editor = imageEditor();
let request = 0;

type Point = { x: number; y: number; };
const shapes = ["Rectangle", "Ellipse", "Line", "Arrow"] as const;
type Shape = typeof shapes[number];
type Stroke = { shape?: Shape; fill?: boolean; erase?: boolean; points: Point[]; color: number; size: number; };
type Tool = "erase" | "shape" | "draw" | "text" | "sticker" | "crop";

function paint(frame: Equicord.ImageFrame, strokes: Stroke[], origin: Point) {
    const { width, height, data } = frame;
    if (!strokes.length) return frame;
    const pixels = new Uint32Array(data.buffer, data.byteOffset, width * height);
    const original = strokes.some(s => s.erase) ? pixels.slice() : undefined;
    for (const { points: path, color, size, shape, fill, erase } of strokes) {
        const radius = size / 2;
        const pixel = new Uint32Array(Uint8Array.of(color >> 16, color >> 8, color, 255).buffer)[0];
        let points = path.map(p => ({ x: p.x + origin.x, y: p.y + origin.y }));
        if (shape) {
            if (points.length < 2) continue;
            const [a, b] = points;
            const mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
            const rx = Math.abs(b.x - a.x) / 2;
            const ry = Math.abs(b.y - a.y) / 2;
            if (shape === "Rectangle") points = [a, { x: b.x, y: a.y }, b, { x: a.x, y: b.y }, a];
            if (shape === "Ellipse") points = Array.from({ length: 97 }, (_, i) => ({
                x: mid.x + rx * Math.cos(i * Math.PI / 48), y: mid.y + ry * Math.sin(i * Math.PI / 48),
            }));
            if (shape === "Arrow") {
                const angle = Math.atan2(a.y - b.y, a.x - b.x);
                const length = 10;
                const wing = (offset: number) => ({
                    x: b.x + length * Math.cos(angle + offset),
                    y: b.y + length * Math.sin(angle + offset),
                });
                const left = wing(Math.PI / 6), right = wing(-Math.PI / 6);
                points = fill ? [a, b] : [a, b, left, right, b];
                if (fill) {
                    const { x, y } = b;
                    const cos = Math.cos(angle), sin = Math.sin(angle);
                    for (let row = Math.max(0, Math.ceil(y - length)); row <= Math.min(height - 1, y + length); row++) {
                        for (let col = Math.max(0, Math.ceil(x - length)); col <= Math.min(width - 1, x + length); col++) {
                            const along = (col - x) * cos + (row - y) * sin;
                            const across = (row - y) * cos - (col - x) * sin;
                            if (along <= length * Math.cos(Math.PI / 6) && Math.abs(across) <= along * Math.tan(Math.PI / 6)) {
                                pixels[row * width + col] = pixel;
                            }
                        }
                    }
                }
            }
            if (fill && (shape === "Rectangle" || shape === "Ellipse")) {
                if (!rx || !ry) continue;
                const first = Math.max(0, Math.ceil(mid.y - ry));
                const end = Math.min(height - 1, Math.floor(mid.y + ry));
                for (let row = first; row <= end; row++) {
                    const t = (row - mid.y) / ry;
                    const half = shape === "Ellipse" ? rx * Math.sqrt(Math.max(0, 1 - t * t)) : rx;
                    const right = Math.min(width - 1, Math.floor(mid.x + half));
                    const left = Math.max(0, Math.ceil(mid.x - half));
                    if (left <= right) pixels.fill(pixel, row * width + left, row * width + right + 1);
                }
                continue;
            }
        }
        let last = points[0];
        for (const point of points) {
            const dx = point.x - last.x;
            const dy = point.y - last.y;
            const steps = Math.max(1, Math.ceil(Math.hypot(dx, dy) / Math.max(1, radius / 2)));
            for (let i = 1; i <= steps; i++) {
                const offset = size % 2 === 0 ? 0.5 : 0;
                const x = Math.round(last.x + dx * i / steps) - offset;
                const y = Math.round(last.y + dy * i / steps) - offset;
                for (let row = Math.max(0, Math.ceil(y - radius)); row <= Math.min(height - 1, y + radius); row++) {
                    const span = Math.sqrt(radius ** 2 - (row - y) ** 2);
                    const start = row * width + Math.max(0, Math.ceil(x - span));
                    const end = row * width + Math.min(width, Math.floor(x + span) + 1);
                    if (start >= end) continue;
                    if (erase && original) pixels.set(original.subarray(start, end), start);
                    else pixels.fill(pixel, start, end);
                }
            }
            last = point;
        }
    }
    return frame;
}

function button(action: string, label: string, active = false, disabled = false): Equicord.UiNode {
    return editorButton({ type: "button", id: action, action, label, disabled, variant: active ? "primary" : "secondary", size: "small" });
}

function slider(id: string, value: number, markers: number[]): Equicord.UiNode {
    return { type: "slider", id, action: id, value, markers, stickToMarkers: false };
}

async function remix(url?: string, channelId = SelectedChannelStore.getChannelId() ?? undefined) {
    const token = ++request;
    try {
        let bytes: Uint8Array;
        if (url) {
            const response = await fetch(url);
            if (!response.ok) throw new Error("Could not load the attachment.");
            bytes = await response.bytes();
        } else {
            const files = await pickFiles({ accept: ".png,.jpg,.jpeg,.webp" });
            if (!files?.length) return;
            bytes = files[0].bytes;
        }
        if (token !== request) return;
        const [source] = await decode(bytes);
        if (token !== request) return;
        if (!source) throw new Error("Invalid image.");
        type Overlay = { text?: string; image?: Equicord.ImageFrame; at: Point; scale: number };
        const initial = {
            turns: 0, flip: false, crop: 0, cropY: 0, linked: true, cropAt: { x: 0.5, y: 0.5 },
            layers: [] as Overlay[], selected: -1, strokes: [] as Stroke[],
        };
        let state = { ...initial };
        let dragging = false;
        function cropFrame() {
            const { turns, crop, cropY, linked, cropAt } = state;
            const w = turns % 2 ? source.height : source.width;
            const h = turns % 2 ? source.width : source.height;
            const width = Math.max(1, Math.round(w * (1 - crop / 50)));
            const height = Math.max(1, Math.round(h * (1 - (linked ? crop : cropY) / 50)));
            const origin = { x: Math.round((width - w) * cropAt.x), y: Math.round((height - h) * cropAt.y) };
            return { w, h, width, height, origin };
        }
        function bounds() {
            const dx = state.crop / 50;
            const dy = (state.linked ? state.crop : state.cropY) / 50;
            const left = dx * state.cropAt.x;
            const top = dy * state.cropAt.y;
            return { left, top, right: left + 1 - dx, bottom: top + 1 - dy };
        }
        let grip = { ...bounds(), x: 0, y: 0, horizontal: 0, vertical: 0 };
        const clamp = (n: number, max = 1) => Math.min(max, Math.max(0, n));
        function dragCrop(kind: string, x: number, y: number) {
            if (kind === "down") {
                const b = bounds();
                const edge = (n: number, a: number, z: number) => Math.abs(n - a) < .055 ? -1 : Math.abs(n - z) < .055 ? 1 : 0;
                grip = { ...b, x, y, horizontal: edge(x, b.left, b.right), vertical: edge(y, b.top, b.bottom) };
                return;
            }
            const { left, right, top, bottom, horizontal: hx, vertical: hy } = grip;
            const dx = x - grip.x;
            const dy = y - grip.y;
            const mx = 1 - right + left;
            const my = 1 - bottom + top;
            let a = clamp(mx - hx * dx, .8);
            let b = clamp(my - hy * dy, .8);
            if (state.linked) a = b = Math.abs(hx * dx) >= Math.abs(hy * dy) ? a : b;
            const offset = (start: number, margin: number, next: number, side: number, delta: number) =>
                next < 1e-6 ? .5 : clamp((start + (side < 0 ? next - margin : side ? 0 : hx || hy ? (next - margin) / 2 : delta)) / next);
            state.cropAt = { x: offset(left, mx, a, hx, dx), y: offset(top, my, b, hy, dy) };
            state.crop = a * 50;
            state.cropY = b * 50;
        }
        let tool: Tool = "crop";
        let color = 0xff0000;
        let brush = 20;
        let shape: Shape = "Rectangle";
        let fill = false;
        const undo: typeof state[] = [];
        function remember() {
            if (undo.length >= 30) undo.shift();
            undo.push({ ...state });
        }
        function update(patch: Partial<Overlay>) {
            state.layers = state.layers.map((layer, i) => i === state.selected ? { ...layer, ...patch } : layer);
        }
        function select(index: number) {
            state.selected = index;
            const layer = state.layers[index];
            if (layer) tool = layer.image ? "sticker" : "text";
        }
        function add(layer: Overlay) {
            if (state.layers.length >= 16) throw new Error("Remove a layer before adding another.");
            state.layers = [...state.layers, layer];
            select(state.layers.length - 1);
        }
        editor.open({
            title: "Remix", filename: "remix", channelId, pointer: "drag",
            previewBox: { width: 480, height: 260 },
            controls() {
                const controls: Equicord.UiNode[] = [
                    { type: "row", gap: 6, children: [
                        button("rotate", "Rotate 90°"), button("flip", "Flip"),
                        button("undo", "Undo", false, !undo.length), button("clear", "Clear"), button("reset", "Reset"),
                    ] },
                    { type: "row", gap: 6, children: [
                        button("tool:draw", "Brush", tool === "draw"), button("tool:erase", "Erase", tool === "erase"),
                        button("tool:crop", "Crop", tool === "crop"), button("tool:shape", "Shape", tool === "shape"),
                        button("tool:text", "Text", tool === "text"), button("tool:sticker", "Sticker", tool === "sticker"),
                    ] },
                ];
                if (tool === "shape") controls.push(
                    { type: "row", gap: 6, children: shapes.map(item => button("shape:" + item, item, shape === item)) },
                    { type: "switch", id: "fill", action: "fill", label: "Fill", value: fill },
                );
                if (tool === "draw" || tool === "shape") controls.push(
                    { type: "color", id: "ink", action: "ink", value: "#" + color.toString(16).padStart(6, "0") },
                    { type: "row", gap: 6, children: [button("color:ff0000", "Red", color === 0xff0000), button("color:5865f2", "Blue", color === 0x5865f2), button("color:ffffff", "White", color === 0xffffff), button("color:000000", "Black", color === 0)] },
                );
                if (tool === "draw" || tool === "shape" || tool === "erase") controls.push(
                    { type: "text", text: `Brush size · ${brush} px` }, slider("brush", brush, [1, 50, 100, 150, 200, 250, 300, 350, 400, 450, 500]),
                );
                const layer = state.layers[state.selected];
                if (tool === "crop") controls.push(
                    { type: "row", gap: 6, children: [button("link", "Original ratio", state.linked), button("free", "Free crop", !state.linked), button("resetCrop", "Reset crop")] },
                    { type: "text", text: (state.linked ? "Crop" : "Horizontal crop") + " · " + Math.round(state.crop) + "% per edge · Drag edges to resize or inside to move" },
                    slider("crop", state.crop, [0, 10, 20, 30, 40]),
                );
                if (tool === "crop" && !state.linked) controls.push(
                    { type: "text", text: "Vertical crop · " + Math.round(state.cropY) + "% per edge" },
                    slider("cropY", state.cropY, [0, 10, 20, 30, 40]),
                );
                if ((tool === "text" || tool === "sticker") && state.layers.length) controls.push(
                    { type: "select", id: "layer", action: "layer", value: String(state.selected),
                        options: state.layers.map((item, i) => ({ value: String(i), label: (i + 1) + ". " + (item.image ? "Sticker" : item.text?.slice(0, 30) || "Text") })) },
                    { type: "row", gap: 6, children: [
                        button("lower", "Move back", false, state.selected <= 0),
                        button("raise", "Move forward", false, state.selected < 0 || state.selected === state.layers.length - 1),
                        button("remove", "Remove", false, !layer),
                    ] },
                );
                if (tool === "text") controls.push(
                    { type: "row", children: [button("addText", "New text layer", false, state.layers.length >= 16)] },
                    { type: "input", id: "caption", action: "caption", value: layer?.text ?? "", placeholder: "Add text" },
                    { type: "text", text: "Drag on the image to position the caption", color: "muted" },
                );
                if (tool === "sticker") controls.push(
                    { type: "row", gap: 6, children: [button("choose", "Add sticker", false, state.layers.length >= 16)] },
                    { type: "text", text: "Size · Drag to position the sticker" }, slider("scale", layer?.scale ?? 30, [5, 25, 50, 100]),
                );
                return controls;
            },
            point(kind, x, y) {
                if (kind !== "down" && kind !== "drag" && kind !== "up") return false;
                if (kind === "down") {
                    dragging = true;
                    remember();
                } else if (!dragging) return false;
                if (kind === "up") dragging = false;
                const point = { x, y };
                if (tool === "text" || tool === "sticker") update({ at: point });
                if (tool === "crop") dragCrop(kind, x, y);
                if (tool === "draw" || tool === "shape" || tool === "erase") {
                    const { width, height, origin } = cropFrame();
                    point.x = x * (width - 1) - origin.x;
                    point.y = y * (height - 1) - origin.y;
                    if (kind === "down") state.strokes = [...state.strokes, { color, size: brush, points: [point], shape: tool === "shape" ? shape : undefined, fill, erase: tool === "erase" }];
                    else {
                        const stroke = state.strokes[state.strokes.length - 1];
                        if (!stroke || stroke.points.length >= 2048) return false;
                        if (stroke.shape) stroke.points[1] = point;
                        else stroke.points.push(point);
                    }
                }
                return true;
            },
            async change(action, value) {
                dragging = false;
                if (action.startsWith("tool:")) {
                    tool = action.slice(5) as Tool;
                    if (tool === "text" || tool === "sticker") {
                        state.selected = state.layers.findLastIndex(item => !!item.image === (tool === "sticker"));
                    }
                    return;
                }
                if (action === "layer") {
                    if (state.layers[Number(value)]) select(Number(value));
                    return;
                }
                if (action.startsWith("color:")) { color = parseInt(action.slice(6), 16); return; }
                if (action === "fill") { fill = !fill; return; }
                if (action.startsWith("shape:")) { shape = shapes.find(item => item === action.slice(6)) ?? shape; return; }
                if (action === "ink") {
                    if (value && /^#?[0-9a-f]{6}$/i.test(value)) color = parseInt(value.replace("#", ""), 16);
                    return;
                }
                if (action === "brush") { brush = Math.min(500, Math.max(1, Math.round(Number(value) || 1))); return; }
                if (action === "undo") { state = undo.pop() ?? state; select(state.selected); return; }
                if (action === "choose") {
                    const [file] = await pickFiles({ accept: ".png,.jpg,.jpeg,.webp,.gif" }) ?? [];
                    if (!file || request !== token) return;
                    const [sticker] = await decode(file.bytes);
                    if (!sticker || request !== token) return;
                    const ratio = Math.min(1, 768 / Math.max(sticker.width, sticker.height));
                    const width = Math.max(1, Math.round(sticker.width * ratio));
                    const height = Math.max(1, Math.round(sticker.height * ratio));
                    const layer = await canvas(width, height, [{ image: sticker, x: 0, y: 0, width, height }]);
                    remember();
                    add({ image: layer, at: { x: 0.5, y: 0.5 }, scale: 30 });
                    return;
                }
                remember();
                if (action === "remove") {
                    state.layers = state.layers.filter((_, i) => i !== state.selected);
                    select(Math.min(state.selected, state.layers.length - 1));
                }
                if (action === "raise" || action === "lower") {
                    const i = state.selected;
                    const j = i + (action === "raise" ? 1 : -1);
                    if (!state.layers[i] || !state.layers[j]) return;
                    state.layers = state.layers.slice();
                    [state.layers[i], state.layers[j]] = [state.layers[j], state.layers[i]];
                    select(j);
                }
                if (action === "scale") update({ scale: Math.max(5, Math.min(100, Number(value) || 30)) });
                if (action === "free" || action === "link") {
                    state.linked = action === "link";
                    state.cropY = state.crop;
                }
                if (action === "cropY") state.cropY = Math.round(Math.max(0, Math.min(40, Number(value) || 0)));
                if (action === "reset") state = { ...initial };
                if (action === "clear" || action === "resetCrop") {
                    if (action === "clear") state.strokes = [];
                    state.crop = state.cropY = 0;
                    state.cropAt = initial.cropAt;
                }
                if (action === "rotate" || action === "flip") {
                    const { w, h } = cropFrame();
                    state.strokes = state.strokes.map(stroke => ({
                        ...stroke,
                        points: stroke.points.map(({ x, y }) => {
                            if (action === "rotate") return { x: h - 1 - y, y: x };
                            return state.turns % 2 ? { x, y: h - 1 - y } : { x: w - 1 - x, y };
                        }),
                    }));
                    if (action === "rotate") state.turns = (state.turns + 1) % 4;
                    else state.flip = !state.flip;
                }
                if (action === "crop") state.crop = Math.round(Math.max(0, Math.min(40, Number(value) || 0)));
                if (action === "addText" || action === "caption") {
                    const text = (value ?? "").slice(0, 256);
                    if (action === "addText" || state.selected < 0) add({ text, at: { x: 0.5, y: 1 }, scale: 100 });
                    else update({ text });
                }
            },
            async preview(output) {
                if (tool !== "crop") return output;
                const { turns, flip } = state;
                const w = turns % 2 ? source.height : source.width;
                const h = turns % 2 ? source.width : source.height;
                const scale = Math.min(480 / w, 260 / h);
                const width = Math.max(1, Math.round(w * scale));
                const height = Math.max(1, Math.round(h * scale));
                const box = bounds();
                const l = Math.round(box.left * (width - 1)), r = Math.round(box.right * (width - 1));
                const t = Math.round(box.top * (height - 1)), b = Math.round(box.bottom * (height - 1));
                const frame = await canvas(width, height, [
                    { image: source, rotate: ([0, 90, 180, 270] as const)[turns], flipX: flip, x: 0, y: 0, width, height },
                    { image: output, x: l, y: t, width: r - l + 1, height: b - t + 1 },
                ]);
                const { data } = frame;
                for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
                    const i = (y * width + x) * 4;
                    if (x < l || x > r || y < t || y > b) {
                        data[i] >>= 1; data[i + 1] >>= 1; data[i + 2] >>= 1;
                        continue;
                    }
                    const dx = Math.min(x - l, r - x), dy = Math.min(y - t, b - y);
                    const handle = dx < 4 && (dy < 13 || Math.abs(y - (t + b) / 2) < 9)
                        || dy < 4 && (dx < 13 || Math.abs(x - (l + r) / 2) < 9);
                    if (handle || !dx || !dy) data.set(handle ? [100, 125, 255, 255] : [255, 255, 255, 255], i);
                }
                return frame;
            },
            async render() {
                const { turns, flip, layers: overlays, strokes } = state;
                const { w, h, width, height, origin } = cropFrame();
                const layers: Parameters<typeof canvas>[2] = [{
                    image: source, rotate: ([0, 90, 180, 270] as const)[turns], flipX: flip,
                    ...origin, width: w, height: h,
                }];
                for (const { image: sticker, text: caption, at, scale } of overlays) {
                    if (sticker) {
                        const ratio = scale / 100 * Math.min(width / sticker.width, height / sticker.height);
                        const sw = Math.max(1, Math.round(ratio * sticker.width));
                        const sh = Math.max(1, Math.round(ratio * sticker.height));
                        layers.push({ image: sticker, width: sw, height: sh,
                            x: Math.round((width - sw) * at.x), y: Math.round((height - sh) * at.y) });
                    }
                    if (caption?.trim()) {
                        const box = Math.min(width, Math.max(56, Math.ceil((caption.length + 3) * Math.max(12, width / 16) * 0.7)));
                        const overlay = await text(box, caption, {
                            size: Math.max(12, Math.min(96, Math.round(width / 16))),
                            color: 0xffffffff, background: 0x000000aa, padding: Math.min(12, Math.floor(width / 4)),
                        });
                        if (overlay.height > height) throw new Error("Use less text or crop less of the image.");
                        layers.push({ image: overlay, x: Math.round((width - box) * at.x), y: Math.round((height - overlay.height) * at.y), width: box, height: overlay.height });
                    }
                }
                return paint(await canvas(width, height, layers), strokes, origin);
            },
        });
    } catch (error) {
        if (token === request) showToast?.(String(error), "critical");
    }
}

const imageMenu: NavContextMenuPatchCallback = (children, { channelId, messageId, attachmentId }) => {
    if (!channelId || !messageId || children.flat().some(row => row?.id === "vc-remix")) return;
    const message = MessageStore.getMessage(channelId, messageId);
    const files = (message?.attachments ?? []).filter((file: { content_type?: string; }) =>
        !file.content_type || /^image\/(png|jpe?g|webp)$/i.test(file.content_type));
    const rows = imageActions(files, attachmentId, /\.(png|jpe?g|webp)$/i,
        "vc-remix", "Remix", url => void remix(url, channelId));
    const group = findGroupChildrenByChildId("copy-text", children);
    if (group) group.splice(group.findIndex(row => row.id === "copy-text") + 1, 0, ...rows);
    else children.push(...rows);
};

definePlugin({
    name: "RemixRevived",
    description: "Edit an image from a message or local file and save the result.",
    tags: ["Customisation", "Fun"],
    authors: [EquicordDevs.MrDiamond, EquicordDevs.meowabyte],
    contextMenus: {
        "channel-attach"(children) {
            children.push({ id: "vc-remix", label: "Remix", onClick: () => void remix() });
        },
        message: imageMenu,
        "image-context": imageMenu,
    },
    stop() {
        request++;
        editor.close();
    },
});
