import { GuildStore } from "@api/Stores";

const PAGE_SIZE = 24;
const CATEGORIES = ["Smileys & People", "Animals & Nature", "Food & Drink", "Activities", "Travel & Places", "Objects", "Symbols", "Flags"];
const options = ["Quick reactions", ...CATEGORIES, "Server emoji"].map(label => ({ label, value: label }));

export class EmojiPicker {
    search = "";
    category = options[0].value;
    page = 0;

    navigate(action: string, value?: string) {
        if (action === "previous") this.page = Math.max(0, this.page - 1);
        else if (action === "next") this.page++;
        else if (action === "search" || action === "category") {
            this.page = 0;
            this.search = action === "search" ? value ?? "" : "";
            if (action === "category") this.category = value || options[0].value;
        }
    }

    render(id: string, quick: string[]) {
        const { search, category } = this;
        const query = search.trim().replace(/^:|:$/g, "").toLowerCase();
        const choices = new Map<string, { label: string; text: string }>();
        const index = CATEGORIES.indexOf(category);
        const server = category === "Server emoji";
        const unicode = query ? equicord.native.searchEmoji?.(query)
            : index >= 0 ? equicord.native.emojiCategory?.(index)
            : server ? [] : quick;
        for (const emoji of unicode ?? []) choices.set(emoji, { label: emoji, text: emoji });
        if (query || server) {
            for (const guild of GuildStore.getGuilds()) {
                for (const emoji of guild.emojis ?? []) {
                    if (!emoji.id || !emoji.name?.toLowerCase().includes(query) || emoji.available === false) continue;
                    choices.set(`${emoji.name}:${emoji.id}`, { label: `:${emoji.name}: (${guild.name})`, text: `<${emoji.animated ? "a" : ""}:${emoji.name}:${emoji.id}>` });
                }
            }
        }
        const pages = Math.max(1, Math.ceil(choices.size / PAGE_SIZE));
        this.page = Math.min(this.page, pages - 1);
        const start = this.page * PAGE_SIZE;
        const items = [...choices].slice(start, start + PAGE_SIZE);
        const controls: Equicord.UiNode[] = [
            { type: "input", id: id + "-search", value: search, placeholder: "Search emoji", action: "search" },
            {
                type: "row",
                gap: 6,
                children: [
                    { type: "select", id: id + "-group", action: "category", options, value: category },
                    { type: "button", id: id + "-prev", label: "Previous", size: "small", disabled: !this.page, action: "previous" },
                    { type: "text", text: `${this.page + 1} / ${pages}` },
                    { type: "button", id: id + "-next", label: "Next", size: "small", disabled: this.page + 1 >= pages, action: "next" },
                ],
            },
        ];
        return { items, controls };
    }
}
