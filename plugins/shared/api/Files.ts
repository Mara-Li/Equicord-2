import { RestAPI } from "@api/RestAPI";

export const pickJson = equicord.files.pickJson.bind(equicord.files);
export const pickFiles = equicord.files.pickFiles.bind(equicord.files);
export const saveJson = equicord.files.saveJson.bind(equicord.files);
export const saveBytes = equicord.files.saveBytes.bind(equicord.files);
export const zipSync = equicord.files.zipSync.bind(equicord.files);
export const attachImage = equicord.files.attachImage?.bind(equicord.files);

type UploadSlot = { id: string | number; upload_url: string; upload_filename: string; };

export async function uploadAttachments(channelId: string, files: { name: string; bytes: Uint8Array; }[], active: () => boolean) {
    const { body } = await RestAPI.post<{ attachments: UploadSlot[]; }>({
        url: `/channels/${channelId}/attachments`,
        body: {
            files: files.map((file, i) => ({
                filename: file.name,
                file_size: file.bytes.byteLength,
                id: String(i),
                is_clip: false
            }))
        }
    });

    if (!active()) return;
    const slots = new Map(body.attachments.map(slot => [String(slot.id), slot]));
    const uploads = files.map((file, i) => {
        const slot = slots.get(String(i));
        if (!slot?.upload_url || !slot.upload_filename) throw new Error("Missing upload slot");
        return { file, slot };
    });
    return Promise.all(uploads.map(async ({ file, slot }) => {
        const result = await fetch(slot.upload_url, { method: "PUT", body: file.bytes });
        if (!result.ok) throw new Error("Upload failed");
        return { id: String(slot.id), uploaded_filename: slot.upload_filename, filename: file.name };
    }));
}
