"use strict";

const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { setImmediate: nextTurn } = require("node:timers/promises");
const vm = require("node:vm");

const relayPath = path.join(__dirname, "../crates/ferrolattice-core/src/calls/relay.js");
const relaySource = readFileSync(relayPath, "utf8");
const widgetOrigin = "https://call.example";
const token = "synthetic-token";

function startRelay(widgetParams) {
    const listeners = new Map();
    const requests = [];
    const polls = [];
    const posted = [];
    const appended = [];
    const removed = [];
    const window = {
        addEventListener(event, callback) {
            listeners.set(event, callback);
        },
    };
    window.top = window;

    const frame = {
        contentWindow: {
            postMessage(data, origin) {
                posted.push({ data: JSON.parse(JSON.stringify(data)), origin });
            },
        },
        remove() {
            removed.push(frame);
        },
    };

    const finished = vm.runInNewContext(relaySource, {
        URL,
        URLSearchParams,
        window,
        history: { replaceState() {} },
        location: { hash: "#" + token },
        document: {
            createElement: () => frame,
            body: { append: (element) => appended.push(element) },
        },
        async fetch(endpoint, options) {
            requests.push({ endpoint, options });
            let body = "";
            if (endpoint === "/start") {
                body = widgetOrigin + "/#?" + widgetParams;
            }
            if (endpoint === "/poll") {
                body = await new Promise((resolve) => polls.push(resolve));
            }
            return { ok: true, text: async () => body };
        },
    }, { filename: relayPath });

    return { listeners, requests, polls, posted, appended, removed, frame, finished };
}

for (const { mode, videoParam, cameraPermission } of [
    { mode: "voice", videoParam: "&initialVideoEnabled=false", cameraPermission: "camera 'none'" },
    { mode: "video", videoParam: "", cameraPermission: "camera" },
]) {
    test(`call relay scopes ${mode} permissions, forwards messages, and closes on pagehide`, async () => {
        const relay = startRelay("widgetId=test-widget" + videoParam);
        await nextTurn();

        assert.deepEqual(relay.appended, [relay.frame]);
        assert.equal(relay.frame.allow, "microphone; autoplay; fullscreen; " + cameraPermission);
        const onMessage = relay.listeners.get("message");
        const data = {
            widgetId: "test-widget",
            api: "fromWidget",
            action: "content_loaded",
            requestId: "test-request",
        };
        const event = { source: relay.frame.contentWindow, origin: widgetOrigin, data };

        onMessage({ ...event, origin: "https://other.example" });
        onMessage({ ...event, source: {} });
        onMessage({ ...event, data: { ...data, widgetId: "other-widget" } });
        onMessage({ ...event, data: { ...data, api: "other-api" } });
        await nextTurn();
        assert.deepEqual(relay.requests.map(({ endpoint }) => endpoint), ["/start", "/poll"]);

        onMessage(event);
        await nextTurn();
        const sends = relay.requests.filter(({ endpoint }) => endpoint === "/send");
        assert.deepEqual(sends.map(({ options }) => JSON.parse(options.body)), [data]);

        const response = { requestId: data.requestId, response: {} };
        assert.equal(relay.polls.length, 1);
        relay.polls.shift()(JSON.stringify(response));
        await nextTurn();
        assert.deepEqual(relay.posted, [{ data: response, origin: widgetOrigin }]);

        const onPagehide = relay.listeners.get("pagehide");
        onPagehide();
        onMessage(event);
        assert.equal(relay.polls.length, 1);
        relay.polls.shift()(JSON.stringify(response));
        await relay.finished;

        assert.deepEqual(relay.removed, [relay.frame]);
        assert.deepEqual(relay.posted, [{ data: response, origin: widgetOrigin }]);
        assert.deepEqual(relay.requests.map(({ endpoint }) => endpoint), [
            "/start", "/poll", "/send", "/poll", "/close",
        ]);
        assert.equal(relay.requests.at(-1).options.keepalive, true);
        for (const { options } of relay.requests) {
            assert.equal(options.headers["X-Call-Token"], token);
        }
    });
}
