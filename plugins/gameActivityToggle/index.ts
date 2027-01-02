import { RestAPI } from "@api/RestAPI";
import { plugins } from "@api/PluginManager";
import { definePluginSettings, SettingsStore } from "@api/Settings";
import { addUserAreaButton, openUserAreaButtonMenu, updateUserAreaButton } from "@api/UserArea";
import { UserStore } from "@api/Stores";
import { getUserSettingLazy, getUserSettingsProto, onUserSettingsChange } from "@api/UserSettings";
import { Devs } from "@utils/constants";
import { showToast } from "@utils/native";
import definePlugin, { OptionType } from "@utils/types";

const ShowCurrentGame = getUserSettingLazy<boolean>("status", "showCurrentGame")!;
const BUTTON_ID = "game-activity-toggle";

const settings = definePluginSettings({
    resumeTimes: {
        type: OptionType.CUSTOM,
        description: "",
        default: {} as Record<string, number>,
    },
    oldIcon: {
        type: OptionType.BOOLEAN,
        description: "Use the old icon style before Discord icon redesign",
        default: false,
        onChange: refreshButton,
    },
    location: {
        type: OptionType.SELECT,
        description: "Where to show the game activity toggle button",
        options: [
            { label: "Next to Mute/Deafen", value: "PANEL", default: true },
            { label: "Equicord Toolbox", value: "TOOLBOX" },
        ],
        onChange: registerButton,
        hidden: () => !toolboxEnabled(),
    },
});

let started = false;
let removeSlot: (() => void) | undefined;
let removeSettingsListener: (() => void) | undefined;
let spotifyAccounts: Connection[] | undefined;
let spotifyRequest = 0;
let spotifyOwner: string | undefined;
let checkingConnections = false;
const changingSpotify = new Set<string>();

const durations = [
    ["For 15 Minutes", 15],
    ["For 1 Hour", 60],
    ["For 8 Hours", 480],
    ["For 24 Hours", 1440],
    ["For 3 Days", 4320],
    ["Forever", 0],
] as const;

let resumeInterval: number | undefined;
let changingGame = false;

function setResume(id: string, minutes: number) {
    const times = { ...settings.store.resumeTimes };
    if (minutes) times[id] = Date.now() + minutes * 60_000;
    else if (id in times) delete times[id];
    else return;
    settings.store.resumeTimes = times;
}

async function toggleActivity(minutes?: number, resume = false) {
    if (changingGame || !started) return;
    const owner = UserStore.getCurrentUser()?.id;
    if (minutes && !owner) return;
    changingGame = true;
    try {
        await ShowCurrentGame.updateSetting(minutes === undefined ? old => old === false : resume);
        if (owner && started) setResume(owner, minutes ?? 0);
    } catch {
        if (!resume) showToast?.("Could not change game activity.", "warning");
    } finally {
        changingGame = false;
        refreshButton();
    }
}

function resumeActivities() {
    const owner = UserStore.getCurrentUser()?.id;
    if (!started || !owner) return;
    const time = settings.store.resumeTimes[owner];
    if (time && !changingGame && getUserSettingsProto()) {
        if (ShowCurrentGame.getSetting() !== false) setResume(owner, 0);
        else if (time <= Date.now()) void toggleActivity(0, true);
    }
    const prefix = `${owner}:spotify:`;
    for (const [key, end] of Object.entries(settings.store.resumeTimes)) {
        if (!key.startsWith(prefix) || changingSpotify.has(key)) continue;
        if (!spotifyAccounts || spotifyOwner !== owner) {
            if (end <= Date.now() && !checkingConnections) {
                checkingConnections = true;
                void loadConnections().then(current => {
                    checkingConnections = false;
                    if (current && spotifyAccounts && spotifyOwner === owner) resumeActivities();
                });
            }
            continue;
        }
        const account = spotifyAccounts.find(c => c.id === key.slice(prefix.length));
        if (!account || account.show_activity === true) setResume(key, 0);
        else if (end <= Date.now()) void changeSpotify(account, 0, true);
    }
}

function pauseChoices(prefix: string, pause: (minutes: number) => void) {
    return durations.map(([label, minutes]) => ({
        id: `${prefix}-${minutes}`,
        label,
        action: () => pause(minutes),
    }));
}

function gameChoices() {
    const owner = UserStore.getCurrentUser()?.id;
    if (!owner || ShowCurrentGame.getSetting() === false) return [];
    return pauseChoices("game", minutes => {
        if (owner === UserStore.getCurrentUser()?.id && ShowCurrentGame.getSetting() !== false) void toggleActivity(minutes);
    });
}

function buttonState() {
    const showGameActivity = ShowCurrentGame.getSetting() !== false;
    return {
        icon: settings.store.oldIcon
            ? "icons/Joystick.svg"
            : showGameActivity ? "equicord/user-area/game-controller.svg" : "equicord/user-area/game-controller-slash.svg",
        tooltip: showGameActivity ? "Disable Game Activity" : "Enable Game Activity",
        slash: settings.store.oldIcon && !showGameActivity,
        contextMenu: true,
        redGlow: !showGameActivity,
    };
}

function refreshButton() {
    if (started && removeSlot) updateUserAreaButton(BUTTON_ID, buttonState());
}

function updateConnections(connections?: Connection[]) {
    spotifyRequest++;
    spotifyOwner = UserStore.getCurrentUser()?.id;
    spotifyAccounts = connections?.filter(c => c.type === "spotify" && !c.revoked);
    refreshButton();
}

async function loadConnections() {
    const owner = UserStore.getCurrentUser()?.id;
    const request = ++spotifyRequest;
    const response = await RestAPI.get<Connection[]>("/users/@me/connections").catch(() => null);
    if (!started || request !== spotifyRequest || owner !== UserStore.getCurrentUser()?.id) return false;
    if (Array.isArray(response?.body)) updateConnections(response.body);
    return true;
}

async function changeSpotify(account: Connection, minutes = 0, resume = false) {
    const owner = UserStore.getCurrentUser()?.id;
    const key = `${owner}:spotify:${account.id}`;
    if (!started || spotifyOwner !== owner || !spotifyAccounts?.includes(account) || changingSpotify.has(key)) return;
    const enabled = Boolean(account.show_activity);
    if ((minutes && (!owner || !enabled)) || (resume && account.show_activity !== false)) return;
    changingSpotify.add(key);
    account.show_activity = !enabled;
    try {
        await RestAPI.patch({ url: `/users/@me/connections/spotify/${account.id}`, body: { show_activity: !enabled } });
        if (owner && started) setResume(key, minutes);
    } catch {
        account.show_activity = enabled;
        if (!resume) showToast?.("Could not change Spotify activity.", "warning");
    } finally {
        changingSpotify.delete(key);
    }
}

async function openActivityMenu(): Promise<void> {
    const owner = UserStore.getCurrentUser()?.id;
    if ((!spotifyAccounts || spotifyOwner !== owner) && !await loadConnections()) return;
    if (!started || !removeSlot) return;
    const enabled = ShowCurrentGame.getSetting() !== false;
    const request = spotifyRequest;
    const items: Equicord.UiMenuItem[] = [{
        id: "vc-toggle-game-activity",
        label: enabled ? "Disable Game Activity" : "Enable Game Activity",
        children: gameChoices(),
        action() {
            if (request !== spotifyRequest || owner !== UserStore.getCurrentUser()?.id) return;
            if (enabled === (ShowCurrentGame.getSetting() !== false)) void toggleActivity();
        },
    }];
    const accounts = spotifyOwner === owner ? spotifyAccounts ?? [] : [];
    for (const account of accounts) {
        const sharing = Boolean(account.show_activity);
        const suffix = accounts.length > 1 ? ` (${account.name || account.id})` : "";
        const toggle = (minutes = 0) => {
            if (request !== spotifyRequest || !removeSlot || Boolean(account.show_activity) !== sharing) return;
            void changeSpotify(account, minutes);
        };
        items.push({
            id: `vc-toggle-spotify-${account.id}`,
            label: `${sharing ? "Disable" : "Enable"} Spotify Activity${suffix}`,
            action: () => toggle(),
            children: sharing && owner ? pauseChoices("spotify", toggle) : undefined,
        });
    }
    openUserAreaButtonMenu(BUTTON_ID, items);
}

const TOOLBOX_KEY = "plugins.EquicordToolbox.enabled";

function toolboxEnabled() {
    return plugins.EquicordToolbox?.started === true;
}

function registerButton() {
    spotifyRequest++;
    removeSlot?.();
    removeSlot = undefined;
    if (!started || (settings.store.location === "TOOLBOX" && toolboxEnabled())) return;
    removeSlot = addUserAreaButton(BUTTON_ID, {
        ...buttonState(),
        onClick: () => void toggleActivity(),
        onContextMenu: () => {
            void openActivityMenu();
        },
    });
}

interface Connection {
    id: string;
    type: string;
    name?: string;
    revoked?: boolean;
    show_activity?: boolean;
}

definePlugin({
    name: "GameActivityToggle",
    description: "Toggle game and Spotify activity or pause either for a set time.",
    tags: ["Activity", "Shortcuts"],
    authors: [Devs.Nuckyz, Devs.RuukuLada],
    isVencord: true,
    settings,

    toolboxActions() {
        if (settings.store.location !== "TOOLBOX") return null;
        const choices = gameChoices().map(choice => ({ ...choice, checked: false }));
        const actions: Equicord.ToolboxActions = {
            "Enable Game Activity": { checked: ShowCurrentGame.getSetting() !== false, action: () => void toggleActivity() },
        };
        if (choices.length) actions["Pause Game Activity"] = { choices };
        return actions;
    },

    start() {
        started = true;
        registerButton();
        SettingsStore.addChangeListener(TOOLBOX_KEY, registerButton);
        removeSettingsListener = onUserSettingsChange(() => {
            refreshButton();
            resumeActivities();
        });
        resumeActivities();
        resumeInterval = setInterval(resumeActivities, 30_000);
    },

    gateway: {
        READY(data: { connected_accounts?: Connection[]; }) {
            updateConnections(Array.isArray(data.connected_accounts) ? data.connected_accounts : undefined);
            resumeActivities();
        },
        USER_CONNECTIONS_UPDATE() {
            updateConnections();
        },
    },

    stop() {
        started = false;
        SettingsStore.removeChangeListener(TOOLBOX_KEY, registerButton);
        clearInterval(resumeInterval);
        resumeInterval = undefined;
        removeSlot?.();
        removeSlot = undefined;
        removeSettingsListener?.();
        removeSettingsListener = undefined;
        updateConnections();
    },
});
