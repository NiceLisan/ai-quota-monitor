<script setup lang="ts">
import { formatClockHm } from "../lib/format";
import type { AnchorAuditRecord } from "../lib/types";

defineProps<{
  logs: AnchorAuditRecord[];
}>();

const emit = defineEmits<{
  close: [];
}>();
</script>

<template>
  <div class="absolute inset-0 z-20 flex flex-col bg-[var(--bg-panel-solid)]">
    <div class="flex items-center justify-between border-b border-[var(--border-panel)] px-3.5 py-2.5">
      <h2 class="text-[13.5px] font-semibold">Codex 自动锚定审计日志</h2>
      <button
        type="button"
        class="rounded bg-[var(--bg-control)] px-2 py-0.5 text-[11px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
        @click="emit('close')"
      >
        返回
      </button>
    </div>

    <div class="slim-scroll flex-1 space-y-2 overflow-y-auto px-3.5 py-3 text-[11px]">
      <div v-if="logs.length === 0" class="py-10 text-center text-[var(--text-muted)]">
        暂无锚定记录（自动锚定默认关闭，开启后在此留存脱敏审计）
      </div>

      <article
        v-for="item in logs"
        :key="item.id"
        class="rounded-lg border border-[var(--border-card)] bg-[var(--bg-card)] p-2.5 space-y-1"
      >
        <div class="flex items-center justify-between gap-2 tabular-nums">
          <span class="font-medium text-[var(--text-primary)]">{{ formatClockHm(item.triggered_at_utc) }}</span>
          <span
            class="rounded px-1.5 py-0.5 text-[9.5px] font-medium"
            :style="
              item.outcome === 'succeeded'
                ? { backgroundColor: 'var(--brand-codex-bg)', color: 'var(--brand-codex-text)' }
                : { backgroundColor: 'var(--status-warn-bg)', color: 'var(--status-warn)' }
            "
          >
            {{ item.outcome }}
          </span>
        </div>
        <div class="text-[10px] text-[var(--text-muted)] tabular-nums">
          耗时 {{ item.duration_ms }}ms
          <span v-if="item.new_resets_at_utc"> · 新重置 {{ formatClockHm(item.new_resets_at_utc) }}</span>
          <span v-if="item.error_code"> · 错误 {{ item.error_code }}</span>
        </div>
        <p v-if="item.reply_preview" class="line-clamp-2 text-[10.5px] text-[var(--text-secondary)]">
          {{ item.reply_preview }}
        </p>
      </article>
    </div>
  </div>
</template>
