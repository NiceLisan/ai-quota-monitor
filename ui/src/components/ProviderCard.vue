<script setup lang="ts">
import { computed } from "vue";
import { formatClockHm, formatUpdatedRelative, providerDotColor } from "../lib/format";
import type { ProviderSnapshot } from "../lib/types";
import QuotaPoolRow from "./QuotaPoolRow.vue";

const props = defineProps<{
  snapshot: ProviderSnapshot;
  nowSecs: number;
  warnThreshold: number;
  dangerThreshold: number;
  codexAnchorEnabled: boolean;
  killSwitchActive: boolean;
}>();

const emit = defineEmits<{
  openAudit: [];
  resetCircuit: [];
}>();

const badgeStyle = computed(() => {
  if (props.snapshot.provider_id === "codex") {
    return {
      backgroundColor: "var(--brand-codex-bg)",
      color: "var(--brand-codex-text)",
    };
  }
  if (props.snapshot.provider_id === "cursor") {
    return {
      backgroundColor: "var(--brand-cursor-bg)",
      color: "var(--brand-cursor-text)",
    };
  }
  return {
    backgroundColor: "rgba(78, 152, 255, 0.16)",
    color: "var(--brand-gemini)",
  };
});

const updatedText = computed(() => formatUpdatedRelative(props.snapshot.captured_at_utc, props.nowSecs));
const dotColor = computed(() => providerDotColor(props.snapshot.provider_id));
const lastAnchorText = computed(() => {
  if (!props.snapshot.last_anchor_at_utc) return null;
  const hm = formatClockHm(props.snapshot.last_anchor_at_utc);
  const ok = props.snapshot.last_anchor_outcome === "succeeded";
  return `上次锚定 ${hm} ${ok ? "✓" : ""}`;
});
</script>

<template>
  <section
    class="rounded-[10px] border border-[var(--border-card)] bg-[var(--bg-card)] px-3 py-2.5"
  >
    <div class="mb-2 flex items-center justify-between gap-2">
      <div class="flex min-w-0 items-center gap-1.5">
        <span class="h-2 w-2 shrink-0 rounded-full" :style="{ backgroundColor: dotColor }" />
        <h2 class="truncate text-[13px] font-semibold text-[var(--text-primary)]">
          {{ snapshot.display_name }}
        </h2>
      </div>

      <div class="flex shrink-0 items-center gap-1">
        <span
          v-if="snapshot.provider_id === 'codex' && codexAnchorEnabled"
          class="rounded px-1.5 py-0.5 text-[9.5px] font-medium"
          :style="
            killSwitchActive
              ? { backgroundColor: 'var(--status-warn-bg)', color: 'var(--status-warn)' }
              : { backgroundColor: 'rgba(46, 204, 143, 0.14)', color: 'var(--brand-codex-text)' }
          "
        >
          {{ killSwitchActive ? "锚定暂停" : "无痕锚定" }}
        </span>

        <span
          v-if="snapshot.plan_badge"
          class="rounded px-1.5 py-0.5 text-[9.5px] font-semibold tracking-wide"
          :style="badgeStyle"
        >
          {{ snapshot.plan_badge }}
        </span>

        <span
          v-if="snapshot.is_backup"
          class="rounded bg-[var(--bg-control)] px-1.5 py-0.5 text-[9.5px] text-[var(--text-secondary)]"
        >
          备用
        </span>

        <span
          v-if="snapshot.degraded && !snapshot.auth_expired"
          class="rounded px-1.5 py-0.5 text-[9.5px] font-medium"
          :style="{ backgroundColor: 'var(--status-warn-bg)', color: 'var(--status-warn)' }"
        >
          缓存
        </span>

        <button
          v-if="snapshot.provider_id === 'codex'"
          type="button"
          title="查看锚定审计日志"
          class="rounded bg-[var(--bg-control)] px-1.5 py-0.5 text-[9.5px] text-[var(--text-secondary)] hover:bg-[var(--bg-control-hover)] hover:text-[var(--text-primary)]"
          @click="emit('openAudit')"
        >
          日志
        </button>
      </div>
    </div>

    <div
      v-if="snapshot.circuit_open"
      class="mb-2 flex items-center justify-between gap-2 rounded-md px-2 py-1 text-[10.5px]"
      :style="{ backgroundColor: 'var(--status-danger-bg)', color: 'var(--status-danger)' }"
    >
      <span>熔断已触发，已停止自动重试</span>
      <button type="button" class="underline" @click="emit('resetCircuit')">恢复</button>
    </div>

    <div v-if="snapshot.pools.length > 0" class="space-y-2.5">
      <QuotaPoolRow
        v-for="pool in snapshot.pools"
        :key="pool.pool_id"
        :provider-id="snapshot.provider_id"
        :pool="pool"
        :now-secs="nowSecs"
        :warn-threshold="warnThreshold"
        :danger-threshold="dangerThreshold"
        :auth-expired="snapshot.auth_expired"
      />
    </div>
    <p v-else class="py-1 text-[11px] text-[var(--text-muted)]">
      {{ snapshot.status_message || "暂无本地额度记录" }}
    </p>

    <div class="mt-2.5 flex items-center justify-between gap-2 border-t border-[var(--border-card)] pt-1.5 text-[10.5px] text-[var(--text-muted)] tabular-nums">
      <span class="truncate">更新时间: {{ updatedText }}</span>
      <div class="flex shrink-0 items-center gap-2">
        <span v-if="lastAnchorText" class="text-[var(--brand-codex-text)]">{{ lastAnchorText }}</span>
        <span>{{ snapshot.source_label }}</span>
      </div>
    </div>
  </section>
</template>
