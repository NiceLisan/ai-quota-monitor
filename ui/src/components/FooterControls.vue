<script setup lang="ts">
const isMac =
  typeof navigator !== "undefined" &&
  /mac/i.test(navigator.platform || navigator.userAgent);

defineProps<{
  autoStart: boolean;
  refreshIntervalMinutes: number;
}>();

const emit = defineEmits<{
  toggleAutoStart: [enabled: boolean];
  changeInterval: [minutes: number];
  quit: [];
}>();

function onIntervalChange(ev: Event) {
  const value = Number((ev.target as HTMLSelectElement).value);
  emit("changeInterval", value);
}
</script>

<template>
  <footer
    class="flex items-center justify-between gap-2 border-t border-[var(--border-panel)] bg-[var(--bg-panel-solid)] px-3.5 py-2.5 text-[11px]"
  >
    <label class="flex cursor-pointer items-center gap-1.5 text-[var(--text-secondary)]">
      <input
        type="checkbox"
        :checked="autoStart"
        class="h-3.5 w-3.5 rounded accent-[var(--brand-gemini)]"
        @change="emit('toggleAutoStart', ($event.target as HTMLInputElement).checked)"
      />
      <span>{{ isMac ? "登录自启" : "开机自启" }}</span>
    </label>

    <div class="flex items-center gap-1.5 text-[var(--text-secondary)]">
      <span>频率:</span>
      <select
        :value="refreshIntervalMinutes"
        class="rounded border border-[var(--border-card)] bg-[var(--bg-control)] px-1.5 py-0.5 text-[11px] text-[var(--text-primary)] outline-none"
        @change="onIntervalChange"
      >
        <option :value="5">每 5 分钟</option>
        <option :value="15">每 15 分钟</option>
        <option :value="30">每 30 分钟</option>
        <option :value="0">仅手动</option>
      </select>
    </div>

    <button
      type="button"
      class="rounded-md px-2.5 py-1 text-[11px] font-medium transition-opacity hover:opacity-90"
      :style="{ backgroundColor: 'var(--status-danger-bg)', color: 'var(--status-danger)' }"
      @click="emit('quit')"
    >
      退出
    </button>
  </footer>
</template>
