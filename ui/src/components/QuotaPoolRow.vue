<script setup lang="ts">
import { computed } from "vue";
import { formatResetLine, pickPoolBarColor } from "../lib/format";
import type { ProviderId, QuotaPoolSnapshot } from "../lib/types";

const props = defineProps<{
  providerId: ProviderId;
  pool: QuotaPoolSnapshot;
  nowSecs: number;
  warnThreshold: number;
  dangerThreshold: number;
  authExpired: boolean;
}>();

const remainingRounded = computed(() => Math.round(props.pool.remaining_percent));
const usedRounded = computed(() =>
  props.pool.used_percent !== null ? Math.round(props.pool.used_percent) : null,
);
const barColor = computed(() =>
  pickPoolBarColor(
    props.providerId,
    props.pool.remaining_percent,
    props.warnThreshold,
    props.dangerThreshold,
    props.authExpired,
  ),
);
const resetText = computed(() => formatResetLine(props.pool, props.nowSecs));
const barWidth = computed(() => `${Math.max(0, Math.min(100, props.pool.remaining_percent))}%`);
</script>

<template>
  <div class="space-y-1">
    <div class="flex items-center justify-between gap-2 text-[11.5px] leading-tight">
      <div class="truncate text-[var(--text-secondary)]">
        <span>{{ pool.display_name }}</span>
        <span
          v-if="pool.show_used_percent && usedRounded !== null"
          class="ml-1 text-[var(--text-muted)] tabular-nums"
        >
          · 已用 {{ usedRounded }}%
        </span>
      </div>
      <span class="shrink-0 font-semibold tabular-nums" :style="{ color: barColor }">
        剩余 {{ remainingRounded }}%
      </span>
    </div>

    <div class="h-[5px] w-full overflow-hidden rounded-full bg-[var(--track-bg)]">
      <div
        class="h-full rounded-full transition-all duration-300"
        :style="{ width: barWidth, backgroundColor: barColor }"
      />
    </div>

    <div class="flex items-center gap-1 text-[10.5px] text-[var(--text-muted)] tabular-nums">
      <span>重置</span>
      <span
        :class="
          pool.state === 'window_expired_pending'
            ? 'text-[var(--status-warn)]'
            : pool.state === 'auth_expired'
              ? 'text-[var(--status-danger)]'
              : 'text-[var(--text-secondary)]'
        "
      >
        {{ resetText }}
      </span>
    </div>
  </div>
</template>
