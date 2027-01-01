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
