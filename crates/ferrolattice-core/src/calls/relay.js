"use strict";

(async () => {
    const token = location.hash.slice(1);
    history.replaceState(null, "", "/");
    if (!token || window.top !== window) return;

    const frame = document.createElement("iframe");
    frame.sandbox = "allow-scripts allow-same-origin allow-forms";
    frame.referrerPolicy = "no-referrer";
    let stopped = false;

    async function request(path, body) {
        const response = await fetch(path, {
            method: "POST", headers: { "X-Call-Token": token }, body,
            mode: "same-origin", credentials: "omit", redirect: "error",
            keepalive: path === "/close",
        });
        if (!response.ok) throw new Error();
        return response.text();
    }

    function stop() {
        if (stopped) return;
        stopped = true;
        frame.remove();
        request("/close").catch(() => {});
    }

    window.addEventListener("pagehide", stop, { once: true });
    try {
        const widget = new URL(await request("/start"));
        const params = new URLSearchParams(widget.hash.slice(2));
        const id = params.get("widgetId");
        if (!id || widget.protocol !== "https:" || stopped) return;

        frame.allow = "microphone; autoplay; fullscreen" +
            (params.get("initialVideoEnabled") === "false" ? "; camera 'none'" : "; camera");

        // Preserve request order even when fetch uses multiple connections.
        let pending = Promise.resolve();
        window.addEventListener("message", ({ source, origin, data }) => {
            if (stopped || source !== frame.contentWindow || origin !== widget.origin ||
                data?.widgetId !== id || !["fromWidget", "toWidget"].includes(data.api)) return;
            pending = pending.then(() => {
                if (stopped) return;
                if (data.api === "fromWidget" && data.action === "io.element.close") return stop();
                return request("/send", JSON.stringify(data));
            }).catch(stop);
        });
        frame.src = widget.href;
        document.body.append(frame);
        while (!stopped) {
            const message = await request("/poll");
            if (message && !stopped) frame.contentWindow.postMessage(JSON.parse(message), widget.origin);
        }
    } finally {
        stop();
    }
})().catch(() => {});
