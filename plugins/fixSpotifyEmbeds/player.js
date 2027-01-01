(volume => {
    if (!location.href.startsWith("https://open.spotify.com/embed/")) {
        if (globalThis === globalThis.top) {
            for (const frame of document.querySelectorAll('iframe[src^="https://open.spotify.com/embed/"]')) {
                frame.contentWindow?.postMessage({ equicordSpotifyVolume: volume }, "https://open.spotify.com");
            }
        }
        return;
    }

    const key = Symbol.for("Equicord.FixSpotifyEmbeds");
    if (globalThis[key]) {
        globalThis[key].volume = volume;
        return;
    }

    const state = globalThis[key] = { volume };
    if (parent !== globalThis) {
        addEventListener("message", ({ source, data }) => {
            const next = data?.equicordSpotifyVolume;
            if (source === parent && Number.isFinite(next) && next >= 0 && next <= 1) state.volume = next;
        });
    }

    const play = Audio.prototype.play;
    Audio.prototype.play = function () {
        this.volume = state.volume;
        return play.apply(this, arguments);
    };
})
