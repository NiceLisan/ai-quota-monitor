<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { cloneConfig, isDraftDirty } from "../lib/draft";
import type { AppConfig } from "../lib/types";

const isMac =
  typeof navigator !== "undefined" &&
  /mac/i.test(navigator.platform || navigator.userAgent);

const props = defineProps<{
  config: AppConfig;
}>();

const emit = defineEmits<{
  close: [];
  save: [config: AppConfig];
}>();

// Manual-save draft pattern (inspired by rozsazoltan/quota-usage-monitor)
const draft = ref<AppConfig>(cloneConfig(props.config));

watch(
  () => props.config,
  (next) => {
    draft.value = cloneConfig(next);
  },
  { deep: true },
);

const dirty = computed(() => isDraftDirty(props.config, draft.value));

function revert() {
  draft.value = cloneConfig(props.config);
}

function submit() {
  emit("save", cloneConfig(draft.value));
}
</script>

<template>
  <div class="absolute inset-0 z-20 flex flex-col bg-[var(--bg-panel-solid)]">
    <div class="flex items-center justify-between border-b border-[var(--border-panel)] px-3.5 py-2.5">
      <h2 class="text-[13.5px] font-semibold">设置（显式保存生效）</h2>
      <button
        type="button"
        class="rounded bg-[var(--bg-control)] px-2 py-0.5 text-[11px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
        @click="emit('close')"
      >
        返回
      </button>
    </div>

    <div class="slim-scroll flex-1 space-y-3 overflow-y-auto px-3.5 py-3 text-[11.5px]">
      <!-- Kill Switch -->
      <section class="rounded-lg border border-[var(--border-card)] bg-[var(--bg-card)] p-2.5 space-y-2">
        <div class="flex items-center justify-between">
          <div>
            <div class="font-semibold text-[var(--status-warn)]">紧急熔断开关（Kill Switch）</div>
            <div class="text-[10px] text-[var(--text-muted)]">开启后立即阻断一切自动锚定触发</div>
          </div>
          <input v-model="draft.auto_anchor.kill_switch" type="checkbox" class="h-4 w-4 accent-[var(--status-warn)]" />
        </div>
      </section>

      <!-- Appearance & Surface -->
      <section class="rounded-lg border border-[var(--border-card)] bg-[var(--bg-card)] p-2.5 space-y-2">
        <h3 class="font-semibold text-[var(--text-primary)]">外观与状态栏</h3>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">主题</span>
          <select v-model="draft.general.theme" class="rounded bg-[var(--bg-control)] px-2 py-0.5 text-[var(--text-primary)]">
            <option value="dark">暗色（推荐）</option>
            <option value="light">浅色</option>
            <option value="system">跟随系统</option>
          </select>
        </label>
        <label v-if="!isMac" class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">任务栏布局</span>
          <select v-model="draft.ui.taskbar_layout" class="rounded bg-[var(--bg-control)] px-2 py-0.5 text-[var(--text-primary)]">
            <option value="compact_2x2">紧凑双行 (2×2)</option>
            <option value="single_line">单行胶囊</option>
            <option value="vertical">竖向任务栏</option>
          </select>
        </label>
        <label v-if="!isMac" class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">任务栏水平偏移 (px)</span>
          <input
            v-model.number="draft.ui.taskbar_offset_x"
            type="number"
            class="w-20 rounded bg-[var(--bg-control)] px-2 py-0.5 text-right tabular-nums"
          />
        </label>
        <label v-if="!isMac" class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">多显示器</span>
          <select v-model="draft.ui.taskbar_multi_monitor" class="rounded bg-[var(--bg-control)] px-2 py-0.5">
            <option value="primary_only">仅主屏</option>
            <option value="all_monitors">全部显示器</option>
          </select>
        </label>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">前台应用聚焦优先</span>
          <input v-model="draft.ui.focus_aware_priority" type="checkbox" class="accent-[var(--brand-gemini)]" />
        </label>
        <label v-if="!isMac" class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">悬浮条全屏自动隐藏</span>
          <input v-model="draft.ui.floating_bar_hide_on_fullscreen" type="checkbox" class="accent-[var(--brand-gemini)]" />
        </label>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">面板空闲回收 WebView2 (秒, 0=常驻)</span>
          <input
            v-model.number="draft.general.webview_idle_teardown_seconds"
            type="number"
            min="0"
            class="w-16 rounded bg-[var(--bg-control)] px-2 py-0.5 text-right tabular-nums"
          />
        </label>
      </section>

      <!-- Data Sources -->
      <section class="rounded-lg border border-[var(--border-card)] bg-[var(--bg-card)] p-2.5 space-y-2">
        <h3 class="font-semibold text-[var(--text-primary)]">数据源安全开关</h3>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">Gemini 本机回环只读探测 (127.0.0.1)</span>
          <input v-model="draft.providers.antigravity.loopback_probe_enabled" type="checkbox" class="accent-[var(--brand-gemini)]" />
        </label>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">Antigravity 宿主偏好</span>
          <select v-model="draft.providers.antigravity.preferred_host" class="rounded bg-[var(--bg-control)] px-2 py-0.5">
            <option value="auto">自动</option>
            <option value="desktop_app">桌面端 App</option>
            <option value="ide">IDE 扩展</option>
          </select>
        </label>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">启用 Cursor 备用扩展槽</span>
          <input v-model="draft.providers.cursor.enabled" type="checkbox" class="accent-[var(--brand-cursor)]" />
        </label>
      </section>

      <!-- Codex Auto Anchor -->
      <section class="rounded-lg border border-[var(--border-card)] bg-[var(--bg-card)] p-2.5 space-y-2">
        <div class="flex items-center justify-between">
          <h3 class="font-semibold text-[var(--text-primary)]">Codex 自动无痕锚定</h3>
          <span class="text-[10px] text-[var(--text-muted)]">仅限 Codex · 强制禁网</span>
        </div>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">启用自动重置锚定（默认关闭）</span>
          <input v-model="draft.auto_anchor.codex.enabled" type="checkbox" class="accent-[var(--brand-codex)]" />
        </label>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">无痕模式（--ephemeral 不留痕）</span>
          <input v-model="draft.auto_anchor.codex.ephemeral_session" type="checkbox" class="accent-[var(--brand-codex)]" />
        </label>
        <label class="block space-y-1">
          <span class="text-[var(--text-secondary)]">锚定提示词</span>
          <input
            v-model="draft.auto_anchor.codex.prompt"
            type="text"
            class="w-full rounded bg-[var(--bg-control)] px-2 py-1 text-[var(--text-primary)] outline-none"
          />
        </label>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">静默时段（跳过自动触发）</span>
          <input v-model="draft.auto_anchor.codex.quiet_hours.enabled" type="checkbox" class="accent-[var(--brand-codex)]" />
        </label>
        <div v-if="draft.auto_anchor.codex.quiet_hours.enabled" class="flex items-center justify-between gap-2 text-[10.5px]">
          <input v-model="draft.auto_anchor.codex.quiet_hours.start" type="time" class="rounded bg-[var(--bg-control)] px-2 py-0.5" />
          <span class="text-[var(--text-muted)]">至</span>
          <input v-model="draft.auto_anchor.codex.quiet_hours.end" type="time" class="rounded bg-[var(--bg-control)] px-2 py-0.5" />
        </div>
        <label class="flex items-center justify-between">
          <span class="text-[var(--text-secondary)]">锚定结果系统通知</span>
          <input v-model="draft.auto_anchor.codex.notify_toast" type="checkbox" class="accent-[var(--brand-codex)]" />
        </label>
      </section>
    </div>

    <div class="flex items-center justify-between gap-2 border-t border-[var(--border-panel)] px-3.5 py-2.5 text-[11px]">
      <span :class="dirty ? 'text-[var(--status-warn)]' : 'text-[var(--text-muted)]'">
        {{ dirty ? "有未保存修改" : "已同步" }}
      </span>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          :disabled="!dirty"
          class="rounded bg-[var(--bg-control)] px-2.5 py-1 text-[var(--text-secondary)] disabled:opacity-40"
          @click="revert"
        >
          还原
        </button>
        <button
          type="button"
          :disabled="!dirty"
          class="rounded px-3 py-1 font-medium text-white disabled:opacity-40"
          :style="{ backgroundColor: 'var(--brand-gemini)' }"
          @click="submit"
        >
          保存并应用
        </button>
      </div>
    </div>
  </div>
</template>
