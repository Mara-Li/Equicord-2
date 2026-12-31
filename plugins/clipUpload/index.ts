import { pickFiles } from "@api/Files";
import { isPluginEnabled } from "@api/PluginManager";
import { RestAPI } from "@api/RestAPI";
import { Settings } from "@api/Settings";
import { ChannelStore, PermissionStore, SelectedChannelStore, UserStore } from "@api/Stores";
import { EquicordDevs, PermissionsBits } from "@utils/constants";
import { openModal } from "@utils/modal";
import { showToast } from "@utils/native";
import definePlugin from "@utils/types";
import { getApplicationId } from "../clipsEnhancements/activity";
import { DISCORD_EPOCH } from "../shared/snowflake";

const CLIP_FOOTER = Uint8Array.from("75756964a1c8529933464db888f083f57a75a5ef".match(/../g)!, pair => parseInt(pair, 16));

let generation = 0;

definePlugin({
    name: "ClipUpload",
    description: "Adds a button to upload a local video file as a Discord clip.",
    tags: ["Media", "Utility"],
    authors: [EquicordDevs.qdnx, EquicordDevs.BachLe2000, EquicordDevs.pandaptable, EquicordDevs.Nyro, EquicordDevs.Jahsohsani],

    stop() {
        generation++;
    },

    contextMenus: {
        "channel-attach"(children, context) {
            const channelId = context.channelId ?? SelectedChannelStore.getChannelId();
            const userId = UserStore.getCurrentUser()?.id;
            if (!channelId || !userId) return;
            const channel = ChannelStore.getChannel(channelId);
            if (channel?.guild_id && !PermissionStore.can(PermissionsBits.ATTACH_FILES, channel)) return;
            children.push([{
                id: "upload-clip",
                label: "Upload Clip File",
                onClick() {
                    const token = ++generation;
                    const current = () => token === generation && channelId === SelectedChannelStore.getChannelId()
                        && userId === UserStore.getCurrentUser()?.id;
                    const now = new Date();
                    const fields: Record<string, string> = {
                        "File name": "clip.mp4",
                        Title: "",
                        "Participant IDs": "",
                        "Created at": new Date(now.getTime() - now.getTimezoneOffset() * 60000).toISOString().slice(0, 16),
                        Message: "",
                        "Application ID": "",
                    };
                    const flags: Record<string, boolean> = { Spoiler: false, Remix: false, Thumbnail: false };
                    let file: { name: string; bytes: Uint8Array; } | undefined;
                    let parseMetadata = false;
                    let picking = false;
                    let uploading = false;
                    const body = (): Equicord.UiNode => ({
                        type: "scroll", gap: 6, maxHeight: 430,
                        children: [
                            { type: "text", text: "File" },
                            { type: "row", align: "center", gap: 8, children: [
                                { type: "button", id: "select", label: "Select File", action: "select", disabled: uploading },
                                { type: "text", text: file?.name ?? "No file selected" },
                            ] },
                            { type: "checkbox", label: "Parse clip metadata from file", value: parseMetadata, action: "metadata" },
                            ...Object.entries(fields).flatMap(([label, value]): Equicord.UiNode[] => [
                                { type: "text", text: label },
                                { type: "input", id: label, value, action: label, multiline: label === "Message" },
                            ]),
                            ...Object.entries(flags).map(([label, value]): Equicord.UiNode => (
                                { type: "checkbox", label, value, action: label }
                            )),
                        ],
                    });
                    const canUpload = () => !!file && !!fields["File name"].trim() && !!fields.Title.trim()
                        && Number.isFinite(new Date(fields["Created at"]).getTime());
                    const footer = (): Equicord.CustomModalFooterButton[] => [
                        { label: "Cancel", action: "cancel", variant: "secondary", disabled: uploading },
                        { label: uploading ? "Uploading" : "Upload", action: "upload", variant: "primary", disabled: uploading || !canUpload() },
                    ];
                    const modal = openModal({
                        title: "Upload Clip File",
                        body: body(),
                        footer: footer(),
                        onClose() {
                            if (generation === token) generation++;
                        },
                        async onAction(action, value) {
                            if (uploading) return;
                            if (action === "cancel" || !current()) {
                                if (generation === token) generation++;
                                modal.close();
                                return;
                            }
                            if (picking) return;
                            if (action === "select") {
                                picking = true;
                                let picked;
                                try {
                                    picked = (await pickFiles({ accept: ".mp4,.m4v" }))?.[0];
                                } catch {
                                    if (current()) showToast?.("Choose an MP4 file up to 32 MiB.", "danger");
                                    return;
                                } finally {
                                    picking = false;
                                }
                                if (!current() || !picked) return;
                                const { name, bytes } = picked;
                                if (!/\.(mp4|m4v)$/i.test(name) || !bytes.length) {
                                    showToast?.("Choose a non-empty MP4 or M4V file.", "danger");
                                    return;
                                }
                                let metadata: { applicationName?: string; applicationId?: string; users?: (string | { id?: string; })[]; } | undefined;
                                for (let i = bytes.indexOf(CLIP_FOOTER[0]); i >= 0; i = bytes.indexOf(CLIP_FOOTER[0], i + 1)) {
                                    if (!CLIP_FOOTER.every((byte, j) => bytes[i + j] === byte)) continue;
                                    const payload = bytes.subarray(i + CLIP_FOOTER.length);
                                    if (parseMetadata) {
                                        try {
                                            const parsed = JSON.parse(new TextDecoder().decode(payload));
                                            metadata = Array.isArray(parsed) ? parsed[0] : parsed;
                                        } catch {
                                            metadata = undefined;
                                        }
                                    }
                                    payload.fill(32);
                                    if (payload.length >= 2) payload.set(new TextEncoder().encode("{}"));
                                    break;
                                }
                                file = picked;
                                if (fields["File name"] === "clip.mp4") fields["File name"] = name;
                                const app = metadata?.applicationName;
                                const extension = name.lastIndexOf(".");
                                fields.Title = (typeof app === "string" && app) || fields.Title || (extension > 0 ? name.slice(0, extension) : name);
                                if (!fields["Application ID"] && typeof metadata?.applicationId === "string" && /^\d{17,20}$/.test(metadata.applicationId)) {
                                    fields["Application ID"] = metadata.applicationId;
                                }
                                if (!fields["Participant IDs"] && Array.isArray(metadata?.users)) {
                                    const ids = metadata.users.map(user => typeof user === "string" ? user : user?.id)
                                        .filter(id => typeof id === "string" && /^\d{17,20}$/.test(id));
                                    fields["Participant IDs"] = [...new Set(ids)].join(", ");
                                }
                                modal.update({ body: body(), footer: footer() });
                                return;
                            }
                            if (Object.hasOwn(fields, action)) {
                                const enabled = canUpload();
                                fields[action] = value ?? "";
                                if (enabled !== canUpload()) modal.update({ footer: footer() });
                                return;
                            }
                            if (action === "metadata" || Object.hasOwn(flags, action)) {
                                if (action === "metadata") parseMetadata = !parseMetadata;
                                else flags[action] = !flags[action];
                                modal.update({ body: body() });
                                return;
                            }
                            if (action !== "upload" || !file) return;

                            const { bytes } = file;
                            const title = fields.Title.trim();
                            const filename = fields["File name"].trim();
                            const created = new Date(fields["Created at"]);
                            const ids = [...new Set(fields["Participant IDs"].split(/[,\s]+/).filter(Boolean))];
                            const game = fields["Application ID"].trim();
                            if (!title || !filename || /[\\/]/.test(filename) || !Number.isFinite(created.getTime())) {
                                showToast?.("Check the title, filename and date.", "danger");
                                return;
                            }
                            if ([game, ...ids].some(id => id && !/^\d{17,20}$/.test(id))) {
                                showToast?.("Enter numeric application and participant IDs.", "danger");
                                return;
                            }

                            const applicationId = game || (isPluginEnabled("ClipsEnhancements")
                                ? getApplicationId(title, Settings.plugins.ClipsEnhancements.richPresenceTagging ?? "whenMatched")
                                : null);
                            const clip = {
                                id: "0", filename, title, is_clip: true,
                                is_spoiler: flags.Spoiler, is_remix: flags.Remix, is_thumbnail: flags.Thumbnail,
                                clip_created_at: created.toISOString(), clip_participant_ids: ids,
                                ...(applicationId ? { application_id: applicationId } : {}),
                            };
                            const url = `/channels/${channelId}`;
                            const content = fields.Message;
                            uploading = true;
                            modal.update({ body: body(), footer: footer() });
                            try {
                                const reservation = await RestAPI.post({
                                    url: url + "/attachments",
                                    body: { content, files: [{ ...clip, file_size: bytes.length, original_content_type: "video/mp4" }] },
                                });
                                if (!current()) return;
                                if (!reservation.ok) throw reservation;
                                const response = reservation.body && typeof reservation.body === "object"
                                    ? reservation.body : JSON.parse(reservation.text);
                                const slot = response?.attachments?.[0];
                                if (!slot?.upload_url || !slot.upload_filename) {
                                    showToast?.("Discord did not return an upload slot.", "danger");
                                    return;
                                }
                                const put = await fetch(slot.upload_url, {
                                    method: "PUT", headers: { "Content-Type": "video/mp4" }, body: bytes,
                                });
                                if (!current()) return;
                                if (!put.ok) throw new Error();
                                const sent = await RestAPI.post({
                                    url: url + "/messages",
                                    body: {
                                        content, allowed_mentions: { parse: [] },
                                        nonce: String((BigInt(Date.now()) - DISCORD_EPOCH) << 22n),
                                        channel_id: channelId, sticker_ids: [], type: 0,
                                        attachments: [{ ...clip, filesize: bytes.length, uploaded_filename: slot.upload_filename }],
                                    },
                                });
                                if (!current()) return;
                                if (!sent.ok) throw sent;
                                generation++;
                                modal.close();
                                showToast?.("Clip uploaded.", "success");
                            } catch (error) {
                                if (!current()) return;
                                const { body, text, message, name } = error as Record<string, any> ?? {};
                                if (name === "AbortError") showToast?.("Upload canceled.", "danger");
                                else if (body?.code === 50174 || /not a valid clip/i.test(body?.message ?? text ?? message ?? "")) {
                                    showToast?.("Use a Discord clip with H.264 video and AAC audio.", "danger");
                                } else showToast?.("Failed to upload clip.", "danger");
                            } finally {
                                uploading = false;
                                if (current()) modal.update({ body: body(), footer: footer() });
                            }
                        },
                    });
                },
            }]);
        },
    },
});
