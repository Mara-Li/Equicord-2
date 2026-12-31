import { UserStore } from "@api/Stores";
import { registerStyle } from "@api/Styles";
import { Devs } from "@utils/constants";
import definePlugin from "@utils/types";

const STYLE_ID = "theme-attributes";

let disposeStyle: (() => void) | null = null;

function escapeCssString(value: string): string {
    return value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

function syncThemeAttributes(userOverride?: Record<string, any>): void {
    const me = userOverride ?? UserStore.getCurrentUser();
    const lines: string[] = [];
    if (me?.id) {
        lines.push(`    --self-user-id: "${escapeCssString(String(me.id))}";`);
        if (typeof me.username === "string") {
            lines.push(`    --self-username: "${escapeCssString(me.username)}";`);
        }
    }
    disposeStyle?.();
    disposeStyle = null;
    if (lines.length > 0) {
        disposeStyle = registerStyle(STYLE_ID, `:root {\n${lines.join("\n")}\n}`);
    }
}

definePlugin({
    name: "ThemeAttributes",
    description: "Adds data attributes to various elements for theming purposes",
    tags: ["Appearance", "Customisation"],
    authors: [Devs.Ven, Devs.Board],
    isVencord: true,

    start() {
        syncThemeAttributes();
    },

    stop() {
        disposeStyle?.();
        disposeStyle = null;
    },

    gateway: {
        READY(data: any) {
            if (data?.user) syncThemeAttributes(data.user);
        },
        USER_UPDATE(data: any) {
            const me = UserStore.getCurrentUser();
            if (data?.id && (!me?.id || data.id === me.id)) {
                syncThemeAttributes(data);
            }
        },
    },
});
