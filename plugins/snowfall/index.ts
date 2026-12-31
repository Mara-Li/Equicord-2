import { draw, viewport } from "@api/Overlay";
import { definePluginSettings } from "@api/Settings";
import { WindowStore } from "@api/Stores";
import { EquicordDevs } from "@utils/constants";
import definePlugin, { OptionType } from "@utils/types";

const settings = definePluginSettings({
    typeOfSnow: {
        description: "Change the type of snow displayed (Affects performance).",
        type: OptionType.SELECT,
        options: [
            { label: "Solid (Highest Performance)", value: "solid" },
            { label: "Text (Medium Performance)", value: "text", default: true },
            { label: "Image (Lowest Performance)", value: "image" },
        ],
    },
    maxSize: {
        description: "Maximum snowflake size",
        type: OptionType.SLIDER,
        default: 30,
        markers: [10, 20, 30, 40, 50],
    },
    speed: {
        description: "Snowfall speed (higher = faster fall)",
        type: OptionType.SLIDER,
        default: 50,
        markers: [50, 100, 200, 300, 400, 500],
    },
    flakesPerSecond: {
        description: "Snowflakes per second (higher = denser snowfall)",
        type: OptionType.SLIDER,
        default: 5,
        markers: [1, 5, 10, 20, 40, 60],
        min: 1,
        max: 60,
    },
});

definePlugin({
    name: "Snowfall",
    description: "Let it snow on Discord",
    tags: ["Appearance"],
    authors: [EquicordDevs.ZcraftElite, EquicordDevs.square],
    settings,
    settingsAboutComponent(): Equicord.UiNode {
        return {
            type: "stack",
            gap: 8,
            children: [
                { type: "heading", title: "Information" },
                { type: "text", text: "This plugin adds a christmas-y snowfall effect on top of Discord's interface. You can change the type of snow in the settings below." },
                { type: "text", text: "NOTE: While on most computers this plugin will not impact performance any more than your average Equicord extension, it may cause some lag on lower end systems." },
            ],
        };
    },
    start() {
        const flakes: {
            x: number; height: number; drift: number; size: number; opacity: number;
            start: number; duration: number; shape: number; angle: number; type: string;
        }[] = [];
        let { typeOfSnow, maxSize, speed, flakesPerSecond } = settings.store;
        let interval = speed;
        let timer: number | undefined;
        setInterval(() => {
            const next = settings.store;
            if (next.typeOfSnow === typeOfSnow && next.maxSize === maxSize
                && next.speed === speed && next.flakesPerSecond === flakesPerSecond) return;
            ({ typeOfSnow, maxSize, speed, flakesPerSecond } = next);
            interval = 1000 / flakesPerSecond;
        }, 5000);

        function syncFocus() {
            if (!WindowStore.isFocused()) {
                if (timer !== undefined) clearInterval(timer);
                timer = undefined;
                return;
            }
            if (timer !== undefined) return;
            timer = setInterval(() => {
                const view = viewport();
                if (!view || view.width <= 0 || view.height <= 0 || flakes.length >= 512) return;
                const { width, height } = view;
                const size = 10 + Math.floor(Math.random() * (maxSize - 9));
                flakes.push({
                    x: Math.floor(Math.random() * (width - size + 1)),
                    height, size, type: typeOfSnow,
                    opacity: (5 + Math.floor(Math.random() * 6)) / 10,
                    angle: Math.floor(height * 0.8 + Math.random() * (height * 0.8 + 1)),
                    drift: Math.floor(Math.random() * 201) - 100,
                    shape: Math.floor(Math.random() * 3),
                    start: Date.now() + 100,
                    duration: height * 500 / settings.store.speed,
                });
            }, interval);
        }

        syncFocus();
        setInterval(() => {
            syncFocus();
            if (!flakes.length) return;
            const now = Date.now();
            const frame: Equicord.OverlayItem[] = [];
            for (let i = 0; i < flakes.length;) {
                const { x, height, drift, size, opacity, start, duration, shape, angle, type } = flakes[i];
                const progress = Math.max(0, now - start) / duration;
                if (progress >= 1) {
                    flakes.splice(i, 1);
                    continue;
                }
                frame.push({
                    x: x + drift * progress,
                    y: progress * (height + 2 * size) - 2 * size,
                    size, opacity: opacity * (1 - progress), round: true,
                    text: type === "text" ? "❄" : undefined,
                    icon: type === "image"
                        ? `equicord/snowfall/${shape}-${Math.floor(progress * angle * 12 / (shape === 1 ? 45 : 60)) % 12}.svg`
                        : undefined,
                });
                i++;
            }
            draw(frame);
        }, 33);
    },
});
