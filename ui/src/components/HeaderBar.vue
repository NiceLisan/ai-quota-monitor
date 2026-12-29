<script setup lang="ts">
defineProps<{
  subtitle: string;
  taskbarEnabled: boolean;
  floatingEnabled: boolean;
  refreshCooldownSecs: number;
  isRefreshing: boolean;
}>();

const emit = defineEmits<{
  refresh: [];
  toggleTaskbar: [];
  toggleFloating: [];
  openSettings: [];
}>();
</script>

<template>
  <header class="flex items-start justify-between gap-2 px-3.5 pt-3 pb-2.5">
    <div class="min-w-0">
      <h1 class="text-[15px] font-semibold leading-tight tracking-tight text-[var(--text-primary)]">
        AI 额度监控
      </h1>
      <p class="mt-0.5 truncate text-[11px] text-[var(--text-secondary)]">
        {{ subtitle }}
      </p>
    </div>

    <div class="flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        class="h-6 rounded-md px-2 text-[11px] font-medium transition-colors"
        :class="
          refreshCooldownSecs > 0 || isRefreshing
            ? 'cursor-not-allowed bg-[var(--bg-control)] text-[var(--text-muted)]'
            : 'bg-[var(--bg-control)] text-[var(--text-primary)] hover:bg-[var(--bg-control-hover)]'
        "
        :disabled="refreshCooldownSecs > 0 || isRefreshing"
        @click="emit('refresh')"
      >
        {{ isRefreshing ? "刷新中" : refreshCooldownSecs > 0 ? `${refreshCooldownSecs}s` : "刷新" }}
      </button>

      <button
        type="button"
        class="h-6 rounded-md px-2 text-[11px] font-medium transition-colors"
        :style="
          taskbarEnabled
            ? { backgroundColor: 'rgba(78, 152, 255, 0.18)', color: 'var(--brand-gemini)' }
            : { backgroundColor: 'var(--bg-control)', color: 'var(--text-secondary)' }
        "
        @click="emit('toggleTaskbar')"
      >
        任务栏{{ taskbarEnabled ? "✓" : "" }}
      </button>

      <button
        type="button"
        class="h-6 rounded-md px-2 text-[11px] font-medium transition-colors"
        :style="
          floatingEnabled
            ? { backgroundColor: 'rgba(46, 204, 143, 0.18)', color: 'var(--brand-codex-text)' }
            : { backgroundColor: 'var(--bg-control)', color: 'var(--text-secondary)' }
        "
        @click="emit('toggleFloating')"
      >
        悬浮条{{ floatingEnabled ? "✓" : "" }}
      </button>

      <button
        type="button"
        title="设置"
        class="flex h-6 w-6 items-center justify-center rounded-md bg-[var(--bg-control)] text-[var(--text-secondary)] transition-colors hover:bg-[var(--bg-control-hover)] hover:text-[var(--text-primary)]"
        @click="emit('openSettings')"
      >
        <svg viewBox="0 0 20 20" class="h-3.5 w-3.5 fill-current">
          <path
            fill-rule="evenodd"
            d="M11.49 3.17c-.38-1.56-2.6-1.56-2.98 0a1.532 1.532 0 01-2.286.948c-1.372-.836-2.942.734-2.106 2.106.54.886.061 2.042-.947 2.287-1.561.379-1.561 2.6 0 2.978a1.532 1.532 0 01.947 2.287c-.836 1.372.734 2.942 2.106 2.106a1.532 1.532 0 012.287.947c.379 1.561 2.6 1.561 2.978 0a1.533 1.533 0 012.287-.947c1.372.836 2.942-.734 2.106-2.106a1.533 1.533 0 01.947-2.287c1.561-.379 1.561-2.6 0-2.978a1.532 1.532 0 01-.947-2.287c.836-1.372-.734-2.942-2.106-2.106a1.532 1.532 0 01-2.287-.947zM10 13a3 3 0 100-6 3 3 0 000 6z"
            clip-rule="evenodd"
          />
        </svg>
      </button>
    </div>
  </header>
</template>
