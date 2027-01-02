import * as DataStore from "@api/DataStore";
import { ChannelStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { Devs } from "@utils/constants";
import { openChannel, openFavorites } from "@utils/native";
import definePlugin from "@utils/types";

interface PreviousChannel {
    guildId: string | null;
    channelId: string | null;
}

let didStart = false;
let pending: PreviousChannel | undefined;
let previous: PreviousChannel | undefined;
let account: string | undefined;

function restore() {
    if (!pending) return;
    if (!pending.channelId) {
        if (pending.guildId === "@favorites" && openFavorites?.()) pending = undefined;
        return;
    }
    const channel = ChannelStore.getChannel(pending.channelId);
    if (!channel) return;
    const guildId = channel.guild_id ?? (pending.guildId?.startsWith("@") ? null : pending.guildId);
    if (openChannel?.(pending.channelId, guildId)) pending = undefined;
}

function restoreChannel({ id }: { id: string }) {
    if (pending?.channelId === id) restore();
}

function save(data: PreviousChannel) {
    previous = data;
    pending = undefined;
    void DataStore.set("KeepCurrentChannel_previousData", data);
}

definePlugin({
    name: "KeepCurrentChannel",
    description: "Attempt to navigate to the channel you were in before switching accounts or loading Discord.",
    tags: ["Utility", "Organisation"],
    authors: [Devs.Nuckyz],
    isVencord: true,

    gateway: {
        "equicord:channel-select"({ channelId, guildId }: PreviousChannel) {
            if (didStart) save({ guildId, channelId });
        },
        "equicord:favorites-select"() {
            if (didStart) save({ guildId: "@favorites", channelId: null });
        },
        READY({ user }) {
            if (account && user?.id && user.id !== account) pending = previous;
            account = user?.id;
            restore();
        },
        GUILD_CREATE({ id }) {
            if (pending?.guildId === id || pending?.guildId === "@favorites") restore();
        },
        CHANNEL_CREATE: restoreChannel,
        CHANNEL_UPDATE: restoreChannel,
        THREAD_CREATE: restoreChannel,
        THREAD_UPDATE: restoreChannel,
        READY_SUPPLEMENTAL: restore,
        THREAD_LIST_SYNC() {
            if (pending?.channelId) restore();
        },
    },

    async start() {
        account = UserStore.getCurrentUser()?.id;
        previous = await DataStore.get<PreviousChannel>("KeepCurrentChannel_previousData");
        if (!previous) {
            const channelId = SelectedChannelStore.getChannelId() ?? null;
            save({ guildId: channelId ? ChannelStore.getChannel(channelId)?.guild_id ?? null : null, channelId });
        } else {
            pending = previous;
            restore();
        }
        didStart = true;
    },

    stop() {
        didStart = false;
        pending = undefined;
        previous = undefined;
        account = undefined;
    },
});
