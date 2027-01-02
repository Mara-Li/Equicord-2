export interface GoogleFontResult {
    family: string;
    displayName: string;
    authors: string[];
}

export async function searchGoogleFonts(query: string): Promise<GoogleFontResult[]> {
    const trimmed = query.trim();
    if (!trimmed) return [];
    try {
        const response = await fetch("https://fonts.google.com/$rpc/fonts.fe.catalog.actions.metadata.MetadataService/FontSearch", {
            method: "POST",
            headers: {
                "content-type": "application/json+protobuf",
                "x-user-agent": "grpc-web-javascript/0.1",
            },
            body: JSON.stringify([[trimmed, null, null, null, null, null, 1], [5], null, 16]),
        });
        if (!response.ok) return [];
        const data = await response.json();
        if (!Array.isArray(data?.[1])) return [];
        return data[1]
            .map((entry: [string, any[]]) => {
                const fontData = entry?.[1];
                if (!Array.isArray(fontData) || typeof fontData[0] !== "string") return null;
                return {
                    family: fontData[0],
                    displayName: typeof fontData[1] === "string" ? fontData[1] : fontData[0],
                    authors: Array.isArray(fontData[2]) ? fontData[2].filter((a: unknown): a is string => typeof a === "string") : [],
                };
            })
            .filter((item: GoogleFontResult | null): item is GoogleFontResult => item !== null)
            .slice(0, 16);
    } catch {
        return [];
    }
}

export async function loadGoogleFont(family: string, weight?: number): Promise<Uint8Array> {
    const encoded = encodeURIComponent(family).replace(/%20/g, "+");
    const css = await fetch(`https://fonts.googleapis.com/css2?family=${encoded}${weight ? `:wght@${weight}` : ""}&display=swap`, {
        headers: { "User-Agent": "Mozilla/5.0 (Macintosh; U; Intel Mac OS X 10_6_8; en-us) AppleWebKit/533.21.1" },
    });
    const link = css.ok && (await css.text()).match(/url\(["']?(https:\/\/fonts\.gstatic\.com\/[^\s"')]+\.[ot]tf)["']?\)/)?.[1];
    if (!link) throw new Error("No compatible font file found.");
    const response = await fetch(link);
    if (!response.ok) throw new Error("Could not download the font.");
    const bytes = await response.bytes();
    if (!bytes.length || bytes.length > 4 << 20) throw new Error("Choose a font under 4 MiB.");
    return bytes;
}
