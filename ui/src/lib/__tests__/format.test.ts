import { describe, expect, it } from "vitest";
import { cloneConfig, isDraftDirty } from "../draft";
import {
  formatCountdownCompact,
  formatResetLine,
  formatUpdatedRelative,
  pickPoolBarColor,
} from "../format";
import type { QuotaPoolSnapshot } from "../types";

describe("format helpers", () => {
  it("formats countdown compactly", () => {
    expect(formatCountdownCompact(17400)).toBe("4h50m");
    expect(formatCountdownCompact(518400)).toBe("6天0h");
    expect(formatCountdownCompact(300)).toBe("5m");
    expect(formatCountdownCompact(20)).toBe("<1m");
    expect(formatCountdownCompact(0)).toBe("0m");
  });

  it("distinguishes active countdown at 100% from full standby", () => {
    const now = 1_798_500_000;
    const active: QuotaPoolSnapshot = {
      pool_id: "gemini_5h",
      display_name: "Gemini · 5h额度",
      remaining_percent: 100,
      used_percent: 0,
      window_minutes: 300,
      resets_at_utc: now + 17400,
      state: "active_countdown",
      show_used_percent: false,
    };
    const standby: QuotaPoolSnapshot = {
      ...active,
      pool_id: "claude_gpt_5h",
      resets_at_utc: null,
      state: "full_standby",
    };

    expect(formatResetLine(active, now)).toContain("(4h50m)");
    expect(formatResetLine(standby, now)).toBe("满额（使用后开始计时）");
  });

  it("formats relative update timestamp", () => {
    const now = 1_798_500_000;
    expect(formatUpdatedRelative(now - 540, now)).toContain("(9分钟前)");
    expect(formatUpdatedRelative(now - 10, now)).toContain("(刚刚)");
  });

  it("picks warn and danger colors at thresholds", () => {
    expect(pickPoolBarColor("codex", 93, 20, 5, false)).toBe("var(--brand-codex)");
    expect(pickPoolBarColor("codex", 18, 20, 5, false)).toBe("var(--status-warn)");
    expect(pickPoolBarColor("codex", 4, 20, 5, false)).toBe("var(--status-danger)");
    expect(pickPoolBarColor("antigravity", 80, 20, 5, true)).toBe("var(--text-muted)");
  });

  it("tracks manual-save draft dirtiness cleanly", () => {
    const original = { refresh: 15, nested: { enabled: false } };
    const draft = cloneConfig(original);
    expect(isDraftDirty(original, draft)).toBe(false);
    draft.nested.enabled = true;
    expect(isDraftDirty(original, draft)).toBe(true);
    expect(original.nested.enabled).toBe(false);
  });
});
