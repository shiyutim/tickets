<script setup>
import { computed, ref, watch, onUnmounted } from "vue";
import { Message } from "@arco-design/web-vue";
import MonitorControls from "./MonitorControls.vue";
import UiIcon from "./common/UiIcon.vue";
import { platforms, projectId, money } from "../services/platforms";
import { runtime, call, readLocal, saveLocal, errorText, startTask, openExternal } from "../services/runtime";
import { proxyAccount, proxyProblem } from "../services/proxies";
import { selectedMonitorRequest } from "../services/monitoring";

const props = defineProps({ platform: { type: String, required: true } });
const emit = defineEmits(["created", "busy"]);
const meta = platforms[props.platform];
const draftKey = `tickets.monitor-project.${props.platform}`;
const saved = readLocal(draftKey, {});
const url = ref(saved.url || "");
const useProxy = ref(saved.useProxy === true);
const project = ref(null);
const customName = ref("");
const missingName = computed(() => project.value?.name === `${meta.name} ${project.value?.id}`);
const screenId = ref("");
const ticketId = ref("");
const loading = ref(false);
const starting = ref(false);
const error = ref("");
const token = ref("");
const tokenRequired = ["maoyan", "fenwandao"].includes(props.platform);
const account = () => ({ cookie: "", token: token.value.trim(), ...proxyAccount(runtime.settings, useProxy.value) });
const screen = computed(() => project.value?.screens.find(item => item.id === screenId.value));
const ticket = computed(() => screen.value?.tickets.find(item => item.id === ticketId.value));
const busy = computed(() => loading.value || starting.value);
const id = computed(() => projectId(url.value, props.platform));
let generation = 0;
let loadedAccount = "";

watch(busy, value => emit("busy", value));
watch(() => [url.value, JSON.stringify(account()), useProxy.value ? runtime.subscriptions[runtime.settings.subscriptionId]?.updatedAt : 0], () => {
    generation++;
    project.value = null; customName.value = ""; screenId.value = ""; ticketId.value = ""; error.value = "";
    saveLocal(draftKey, { url: url.value, useProxy: useProxy.value });
});
onUnmounted(() => { generation++; });

async function loadProject() {
    if (busy.value) return;
    error.value = "";
    if (!id.value) { error.value = "请输入该平台的官方活动链接或项目编号"; return; }
    if (tokenRequired && !account().token) { error.value = `请填写${meta.name}登录 Token 后加载活动`; return; }
    if (useProxy.value) {
        const problem = proxyProblem(runtime.settings, runtime.subscriptions);
        if (problem) { error.value = problem; return; }
    }
    const version = ++generation;
    const credentials = account();
    loading.value = true;
    project.value = null; screenId.value = ""; ticketId.value = "";
    try {
        const result = await call("monitor_project", { platform: props.platform, projectId: id.value, account: credentials });
        if (version !== generation) return;
        if (!result?.id || !Array.isArray(result.screens)) throw new Error("平台未返回有效的活动和场次，请稍后重试");
        project.value = result;
        loadedAccount = JSON.stringify(credentials);
        if (result.screens.length === 1) screenId.value = result.screens[0].id;
    } catch (value) { if (version === generation) error.value = errorText(value); }
    finally { loading.value = false; }
}

function selectScreen(item) {
    screenId.value = item.id;
    ticketId.value = "";
}

async function startMonitor(options) {
    if (busy.value || !ticket.value) return;
    error.value = "";
    if (loadedAccount !== JSON.stringify(account())) { error.value = "登录信息或代理已变化，请重新加载活动"; return; }
    if (useProxy.value) {
        const problem = proxyProblem(runtime.settings, runtime.subscriptions);
        if (problem) { error.value = problem; return; }
    }
    starting.value = true;
    try {
        const created = await startTask(selectedMonitorRequest({
            platform: props.platform, project: { ...project.value, name: (missingName.value && customName.value.trim()) || project.value.name }, screen: screen.value, ticket: ticket.value,
            account: account(), options,
        }));
        Message.success("监控已添加，仅在所选票档有票时提醒");
        emit("created", created);
    } catch (value) { error.value = errorText(value); }
    finally { starting.value = false; }
}
</script>

<template>
    <div class="monitor-workspace">
        <p v-if="error" class="notice error" role="alert">{{ error }}</p>
        <section class="panel connection-panel">
            <div class="section-heading"><span class="section-icon"><UiIcon name="link" /></span><div><h2>{{ meta.name }}活动</h2><p>支持指定场次、单个票档余票提醒</p></div><span class="pill">仅支持监控</span></div>
            <form class="stack-form" @submit.prevent="loadProject">
                <label class="field-label" :for="`${platform}-project`">活动链接或编号</label>
                <input :id="`${platform}-project`" v-model="url" class="text-input" :disabled="busy" placeholder="粘贴官方活动链接或项目编号" autocomplete="off" />
                <small class="field-hint">{{ id ? `已识别项目 ${id}` : '支持官方分享链接或直接填写项目编号' }}</small>
                <template v-if="tokenRequired">
                    <label class="field-label" :for="`${platform}-token`">{{ meta.name }}登录 Token</label>
                    <input :id="`${platform}-token`" v-model="token" class="text-input" type="password" :disabled="busy" autocomplete="off" placeholder="填写自己的登录 Token" />
                    <small class="field-hint">从已登录的官方页面请求中获取 Token，仅保留在本次运行中，过期后请更新并重新加载。</small>
                </template>
                <div class="button-row">
                    <label class="check-label"><input type="checkbox" v-model="useProxy" :disabled="busy" />使用全局代理</label>
                    <router-link v-if="useProxy" to="/settings" class="text-button">代理设置</router-link>
                    <button class="button primary" :disabled="busy || !runtime.ready" type="submit"><UiIcon :name="loading ? 'refresh' : 'search'" />{{ loading ? '正在加载…' : '加载活动' }}</button>
                    <button class="text-button" type="button" @click="openExternal(meta.home)">打开{{ meta.name }}官网<UiIcon name="launch" /></button>
                </div>
            </form>
        </section>
        <section v-if="project" class="panel event-panel">
            <div class="event-summary">
                <img v-if="project.image" :src="project.image" class="event-cover" alt="活动海报" referrerpolicy="no-referrer" @error="project.image = ''" />
                <div class="event-summary-text"><span class="pill">{{ meta.name }}</span><h2>{{ project.name }}</h2><p v-if="project.venue">{{ project.venue }}</p><small>项目编号 {{ project.id }}</small></div>
            </div>
            <label v-if="missingName" class="field space-top"><span class="field-label">监控名称（可选）</span><input v-model="customName" class="text-input" :disabled="busy" maxlength="300" placeholder="填写活动名称，方便辨认通知" /></label>
            <div class="section-rule"></div>
            <div class="section-heading"><div><h2>选择场次与票档</h2><p>售罄票档也可选择；每个任务仅监控一个票档</p></div></div>
            <div class="field-label">场次</div>
            <div class="option-grid"><button v-for="item in project.screens" :key="item.id" class="option-card" :class="{ chosen: screenId === item.id }" :aria-pressed="screenId === item.id" :disabled="busy" @click="selectScreen(item)"><span>{{ item.name }}</span><UiIcon v-if="screenId === item.id" name="check" /></button></div>
            <p v-if="!project.screens.length" class="field-hint">暂无场次，请稍后重新加载。</p>
            <template v-if="screen">
                <div class="field-label space-top">仅监控此票档</div>
                <div class="option-grid ticket-options"><button v-for="item in screen.tickets" :key="item.id" class="option-card" :class="{ chosen: ticketId === item.id }" :aria-pressed="ticketId === item.id" :disabled="busy" @click="ticketId = item.id"><span>{{ item.name }}</span><strong v-if="item.price != null">¥ {{ money(item.price) }}</strong><small v-if="item.status">{{ item.status }}</small><UiIcon v-if="ticketId === item.id" name="check" /></button></div>
                <p v-if="!screen.tickets.length" class="field-hint">该场次暂无票档，请稍后重新加载。</p>
            </template>
        </section>
        <MonitorControls v-if="project" :platform="platform" :locked="busy" :ready="Boolean(ticket)" :selection="ticket ? `${screen.name} · ${ticket.name}` : ''" @start="startMonitor" />
    </div>
</template>

<style scoped>
.monitor-workspace { display: grid; gap: 20px; }
.monitor-workspace .section-heading > .pill { margin-left: auto; }
.monitor-workspace .button-row { margin-top: 12px; flex-wrap: wrap; }
</style>
