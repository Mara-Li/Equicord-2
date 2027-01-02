import { MessageStore, SelectedChannelStore } from "@api/Stores";

interface Attachment {
    content_type?: string;
    id: string;
    filename: string;
    url?: string;
    proxy_url?: string;
}

export function imageTarget({ channelId, messageId, attachmentId, emojiId, stickerId }: Equicord.ContextMenuContext) {
    if (!channelId && attachmentId) channelId = SelectedChannelStore.getChannelId() ?? undefined;
    if (!channelId || emojiId || stickerId) return { channelId, messageId, attachmentId, message: undefined };
    const target = messageId ? MessageStore.getMessage(channelId, messageId)
        : attachmentId ? MessageStore.getMessages(channelId).find(msg =>
            (msg.message_snapshots?.[0]?.message ?? msg).attachments?.some((file: Attachment) => file.id === attachmentId)
        ) : undefined;
    return { channelId, messageId: target?.id, message: target?.message_snapshots?.[0]?.message ?? target, attachmentId };
}

/** Phoenix can omit the clicked attachment ID when opening a message menu. */
export function imageActions(
    files: Attachment[], attachmentId: string | undefined, supported: (file: Attachment) => boolean,
    id: string, label: string, open: (url: string) => void,
): Equicord.ContextMenuRow[] {
    const images = files.flatMap(file => {
        if (attachmentId && attachmentId !== file.id) return [];
        const url = file.proxy_url ?? file.url;
        if (!supported(file) || !url?.startsWith("https://")) return [];
        return [{ id: id + "-" + file.id, label: file.filename, onClick: () => open(url) }];
    });
    if (!images.length) return [];
    if (images.length === 1) return [{ ...images[0], id, label }];
    return [{ id, label, children: images.map((image, i) => ({ ...image, label: (i + 1) + ". " + image.label })) }];
}
