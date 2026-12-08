import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { computed, effectScope, nextTick, reactive, ref, watch } from "vue";
import { parse, compileScript } from "vue/compiler-sfc";

const filename = "TicketWorkspace.vue";
const { descriptor } = parse(readFileSync(new URL("../src/components/TicketWorkspace.vue", import.meta.url), "utf8"), { filename });
const setup = compileScript(descriptor, { id: "order-status-test" }).scriptSetupAst
    .filter(node => node.type !== "ImportDeclaration")
    .map(node => descriptor.scriptSetup.content.slice(node.start, node.end)).join("\n");
const flush = () => new Promise(resolve => setImmediate(resolve));

function workspace(t, { platform = "bilibili", monitoring = false } = {}) {
    const hooks = {};
    const events = new EventTarget();
    const runtime = reactive({
        ready: true, accounts: { items: [] }, settings: {}, subscriptions: {}, clock: null,
    });
    const calls = [], dialogs = [];
    let shared = "busy", marker = "A", validations = 0;
    let readStatus = async () => shared;
    const scope = effectScope();
    const result = scope.run(() => runInNewContext(
        setup + "\n({ orderStatus, orderBlocked, refreshPendingOrder, openOrders, acknowledgeOrder, start, error })",
        {
            computed, nextTick, reactive, ref, watch, runtime, window: events, desktop: true,
            defineProps: () => ({ platform, monitoring }), defineEmits: () => () => {},
            platforms: { bilibili: { orders: "https://show.bilibili.com/platform/orderList.html" }, dm: {} },
            openExternal: async url => { calls.push({ command: "openExternal", url }); },
            readLocal: (_, fallback) => fallback, cleanAccountDraft: value => value,
            saveLocal: () => {}, currentTask: () => null, isActive: () => false,
            resolveAccount: () => null, proxyAccount: () => ({}), projectId: () => "",
            onMounted: fn => { hooks.mount = fn; },
            onActivated: fn => { hooks.activate = fn; },
            onDeactivated: fn => { hooks.deactivate = fn; },
            onBeforeUnmount: fn => { hooks.unmount = fn; },
            errorText: String, Modal: { confirm: dialog => dialogs.push(dialog) },
            Message: { warning: () => {} },
            validateSelection: () => { validations++; return "mock validation"; },
            startTask: () => assert.fail("unexpected task start"),
            call: async (command, args) => {
                calls.push({ command, args });
                if (command === "bilibili_order_status") return readStatus();
                if (command === "bilibili_pending_order_id") return marker;
                assert.equal(command, "acknowledge_bilibili_order");
                if (args.expectedId !== marker) throw new Error("stale marker");
                marker = null;
                shared = "clear";
            },
        }
    ));
    t.after(() => { hooks.unmount?.(); scope.stop(); });
    return {
        ...result, calls, dialogs, hooks,
        setStatus: value => { shared = value; },
        setMarker: value => { marker = value; shared = "review"; },
        setReader: reader => { readStatus = reader; },
        validations: () => validations,
        focus: () => events.dispatchEvent(new Event("focus")),
    };
}

test("focus refreshes shared submission status after another process succeeds", async t => {
    const view = workspace(t);
    assert.equal(view.orderBlocked.value, true);
    view.hooks.mount();
    view.hooks.activate();
    await flush();
    assert.equal(view.calls.length, 1);
    assert.equal(view.orderStatus.value, "busy");
    await view.acknowledgeOrder();
    await view.start();
    assert.equal(view.dialogs.length, 0);
    assert.equal(view.validations(), 0);

    view.setStatus("clear");
    view.focus();
    await flush();
    assert.equal(view.orderStatus.value, "clear");
    assert.equal(view.orderBlocked.value, false);
    await view.start();
    assert.equal(view.validations(), 1);

    view.hooks.deactivate();
    const calls = view.calls.length;
    view.setStatus("review");
    view.focus();
    await flush();
    assert.equal(view.calls.length, calls);
    view.hooks.activate();
    await flush();
    assert.equal(view.orderStatus.value, "review");
    assert.equal(view.orderBlocked.value, true);
});

test("latest status wins, read failures keep purchase blocked, and manual refresh recovers", async t => {
    const view = workspace(t);
    let resolveOld;
    view.setReader(() => new Promise(resolve => { resolveOld = resolve; }));
    view.hooks.mount();
    assert.equal(view.orderStatus.value, "checking");
    assert.equal(view.orderBlocked.value, true);
    view.setReader(async () => "review");
    await view.refreshPendingOrder();
    resolveOld("clear");
    await flush();
    assert.equal(view.orderStatus.value, "review");
    assert.equal(view.orderBlocked.value, true);
    await view.start();
    assert.equal(view.validations(), 0);

    view.setReader(async () => { throw new Error("mock read failure"); });
    await view.refreshPendingOrder();
    assert.equal(view.orderStatus.value, "unavailable");
    assert.equal(view.orderBlocked.value, true);
    view.setReader(async () => "clear");
    await view.refreshPendingOrder();
    assert.equal(view.orderBlocked.value, false);
});

test("returning from the official order list cannot acknowledge a different submission", async t => {
    const view = workspace(t);
    view.setMarker("A");
    view.hooks.mount();
    await flush();
    await view.acknowledgeOrder();
    assert.equal(view.dialogs.length, 0);
    assert.match(descriptor.template.content, /@click="openOrders">查看官方订单<\/button>/);
    await view.openOrders();
    assert.deepEqual(view.calls.slice(-2), [
        { command: "bilibili_pending_order_id", args: undefined },
        { command: "openExternal", url: "https://show.bilibili.com/platform/orderList.html" },
    ]);

    view.setMarker("B");
    view.focus();
    await flush();
    await view.acknowledgeOrder();
    assert.equal(view.dialogs.length, 0);
    assert.equal(view.orderStatus.value, "review");
    assert.match(view.error.value, /重新查看官方订单/);

    await view.openOrders();
    await view.acknowledgeOrder();
    await view.dialogs[0].onOk();
    assert.equal(view.orderStatus.value, "clear");
    assert.deepEqual(view.calls.filter(call => call.command === "acknowledge_bilibili_order")
        .map(call => call.args.expectedId), ["B"]);
});

test("a marker replaced before confirmation is checked against the original review", async t => {
    const view = workspace(t);
    view.setMarker("A");
    view.hooks.mount();
    await flush();
    await view.openOrders();
    view.setMarker("B");
    await view.acknowledgeOrder();
    await view.dialogs[0].onOk();
    assert.match(view.error.value, /stale marker/);
    assert.equal(view.orderStatus.value, "review");
    assert.equal(view.calls.find(call => call.command === "acknowledge_bilibili_order").args.expectedId, "A");
});

test("refreshing the shared status never changes the marker captured by an old dialog", async t => {
    const view = workspace(t);
    view.setMarker("A");
    view.hooks.mount();
    await flush();
    await view.openOrders();
    await view.acknowledgeOrder();
    await view.acknowledgeOrder();
    await view.dialogs[0].onOk();
    assert.equal(view.orderStatus.value, "clear");

    view.setMarker("B");
    view.focus();
    await flush();
    await view.dialogs[1].onOk();
    assert.equal(view.orderStatus.value, "review");
    assert.equal(view.orderBlocked.value, true);
    assert.match(view.error.value, /stale marker/);
    assert.deepEqual(view.calls.filter(call => call.command === "acknowledge_bilibili_order")
        .map(call => call.args.expectedId), ["A", "A"]);
});

test("Damai and monitoring views do not subscribe to Bilibili submission status", t => {
    for (const options of [{ platform: "dm" }, { monitoring: true }]) {
        const view = workspace(t, options);
        assert.equal(view.hooks.mount, undefined);
        assert.equal(view.orderBlocked.value, false);
        assert.equal(view.calls.length, 0);
    }
});
