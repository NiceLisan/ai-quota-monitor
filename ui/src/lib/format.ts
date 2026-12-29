import type { ProviderId, QuotaPoolSnapshot } from "./types";

export function formatCountdownCompact(remainingSecs: number): string {
  if (remainingSecs <= 0) return "0m";
  if (remainingSecs < 60) return "<1m";
  const totalMins = Math.floor(remainingSecs / 60);
  const days = Math.floor(totalMins / (24 * 60));
  const remHours = Math.floor((totalMins % (24 * 60)) / 60);
  const remMins = totalMins % 60;
  if (days > 0) {
    return `${days}天${remHours}h`;
  }
  if (remHours > 0) {
    return `${remHours}h${String(remMins).padStart(2, "0")}m`;
  }
  return `${remMins}m`;
}

export function formatClockHm(epochSecs: number): string {
  const d = new Date(epochSecs * 1000);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

export function formatDateTimeCompact(epochSecs: number, nowSecs: number): string {
  const d = new Date(epochSecs * 1000);
  const now = new Date(nowSecs * 1000);
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  const hm = formatClockHm(epochSecs);
  if (sameDay) return hm;
  const mo = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${mo}-${day} ${hm}`;
}

export function formatResetLine(pool: QuotaPoolSnapshot, nowSecs: number): string {
  if (pool.state === "full_standby") {
    return "满额（使用后开始计时）";
  }
  if (pool.state === "window_expired_pending") {
    return "窗口已重置（待确认）";
  }
  if (pool.state === "anchoring") {
    return "正在无痕锚定新周期...";
  }
  if (pool.state === "auth_expired") {
    return "登录态已过期";
  }
  if (pool.state === "active_countdown" && pool.resets_at_utc !== null) {
    const diff = pool.resets_at_utc - nowSecs;
    return `${formatDateTimeCompact(pool.resets_at_utc, nowSecs)} (${formatCountdownCompact(diff)})`;
  }
  return "待检测";
}

export function formatUpdatedRelative(capturedAtUtc: number, nowSecs: number): string {
  if (capturedAtUtc <= 0) return "尚未更新";
  const timeStr = formatClockHm(capturedAtUtc);
  const diffSecs = Math.max(0, nowSecs - capturedAtUtc);
  if (diffSecs < 60) {
    return `${timeStr} (刚刚)`;
  }
  const mins = Math.floor(diffSecs / 60);
  if (mins < 60) {
    return `${timeStr} (${mins}分钟前)`;
  }
  const hours = Math.floor(mins / 60);
  if (hours < 24) {
    return `${timeStr} (${hours}小时前)`;
  }
  const days = Math.floor(hours / 24);
  return `${timeStr} (${days}天前)`;
}

export function pickPoolBarColor(
  providerId: ProviderId,
  remainingPercent: number,
  warnThreshold: number,
  dangerThreshold: number,
  authExpired: boolean,
): string {
  if (authExpired) return "var(--text-muted)";
  if (remainingPercent <= dangerThreshold) return "var(--status-danger)";
  if (remainingPercent <= warnThreshold) return "var(--status-warn)";
  switch (providerId) {
    case "antigravity":
      return "var(--brand-gemini)";
    case "codex":
      return "var(--brand-codex)";
    case "cursor":
      return "var(--brand-cursor)";
  }
}

export function providerDotColor(providerId: ProviderId): string {
  switch (providerId) {
    case "antigravity":
      return "var(--brand-gemini)";
    case "codex":
      return "var(--brand-codex)";
    case "cursor":
      return "var(--brand-cursor)";
  }
}
