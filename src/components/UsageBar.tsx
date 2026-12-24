import type { CSSProperties } from "react";
import type { UsageInfo } from "../types";
import { formatProviderUsageError, formatUsageError } from "../lib/usageError";

interface UsageBarProps {
  usage?: UsageInfo;
  loading?: boolean;
  /** The account is of another provider than Codex. */
  isProvider?: boolean;
}

export function formatResetTime(resetAt: number | null | undefined): string {
  if (!resetAt) return "";
  const now = Math.floor(Date.now() / 1000);
  const diff = resetAt - now;
  if (diff <= 0) return "now";
  if (diff < 60) return `${diff}s`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m`;
  if (diff < 86_400) {
    return `${Math.floor(diff / 3600)}h ${Math.floor((diff % 3600) / 60)}m`;
  }
  return `${Math.floor(diff / 86_400)}d ${Math.floor((diff % 86_400) / 3600)}h`;
}

let monthFormatter: Intl.DateTimeFormat | undefined;

function formatExactResetTime(resetAt: number | null | undefined): string {
  if (!resetAt) return "";

  const date = new Date(resetAt * 1000);
  monthFormatter ??= new Intl.DateTimeFormat(undefined, { month: "long" });
  const month = monthFormatter.format(date);
  const day = date.getDate();
  const minutes = String(date.getMinutes()).padStart(2, "0");
  const period = date.getHours() >= 12 ? "PM" : "AM";
  const hour12 = date.getHours() % 12 || 12;

  return `${month} ${day}, ${hour12}:${minutes} ${period}`;
}

function formatWindowDuration(minutes: number | null | undefined): string {
  if (!minutes) return "";
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  return `${Math.floor(hours / 24)}d`;
}

function RateLimitBar({
  label,
  explicitLabel,
  usedPercent,
  windowMinutes,
  resetsAt,
}: {
  label: string;
  explicitLabel?: string;
  usedPercent: number;
  windowMinutes?: number | null;
  resetsAt?: number | null;
}) {
  // Calculate remaining percentage
  const remainingPercent = Math.max(0, 100 - usedPercent);
  
  // Color based on remaining (green = plenty left, red = almost none left)
  const colorClass =
    remainingPercent <= 10
      ? "sw-critical"
      : remainingPercent <= 30
        ? "sw-low"
        : "sw-normal";

  const windowLabel = formatWindowDuration(windowMinutes);
  const resetLabel = formatResetTime(resetsAt);
  const exactResetLabel = formatExactResetTime(resetsAt);

  return (
    <div className="sw-meter space-y-1">
      <div className="flex justify-between text-xs text-gray-500 dark:text-gray-400">
        <span data-provider={explicitLabel || undefined} title={exactResetLabel}>
          {explicitLabel ?? (windowMinutes === 10080 ? "Weekly" : windowLabel ? `${windowLabel} limit` : label)}
          {resetLabel && (
            <small title={exactResetLabel} aria-description={exactResetLabel}>
              {resetLabel === "now" ? " Resets now" : ` Resets in ${resetLabel}`}
            </small>
          )}
        </span>
        <b>{remainingPercent.toFixed(0)}% left</b>
      </div>
      <div
        aria-hidden="true"
        className={`sw-track ${colorClass}`}
        style={{ "--remaining": `${Math.min(remainingPercent, 100)}%` } as CSSProperties}
      />
    </div>
  );
}

export function UsageBar({
  usage,
  loading,
  isProvider = false,
}: UsageBarProps) {
  if (loading && !usage) {
    return (
      <div className="space-y-2">
        <div className="text-xs text-gray-400 dark:text-gray-500 italic animate-pulse">
          Fetching usage...
        </div>
        <div className="h-1.5 bg-gray-100 dark:bg-gray-800 rounded-full overflow-hidden animate-pulse">
          <div className="h-full w-2/3 bg-gray-200 dark:bg-gray-700"></div>
        </div>
      </div>
    );
  }

  if (!usage) {
    return (
      <div className="text-xs text-gray-400 dark:text-gray-500 italic py-1 animate-pulse">
        Fetching usage...
      </div>
    );
  }

  if (usage.error) {
    const { title, message } = isProvider
      ? formatProviderUsageError(usage.error)
      : formatUsageError(usage.error);
    return (
      <div className="py-1 text-xs text-gray-500 dark:text-gray-400" role="status">
        <div className="font-medium text-gray-700 dark:text-gray-300">{title}</div>
        <div>{message}</div>
      </div>
    );
  }

  const multiWindows = usage.windows && usage.windows.length > 0 ? usage.windows : null;
  const hasPrimary = usage.primary_used_percent !== null && usage.primary_used_percent !== undefined;
  const hasSecondary = usage.secondary_used_percent !== null && usage.secondary_used_percent !== undefined;

  if (!multiWindows && !hasPrimary && !hasSecondary) {
    return (
      <div className="text-xs text-gray-400 dark:text-gray-500 italic py-1">
        No rate limit data
      </div>
    );
  }

  return (
    <div className="sw-meters space-y-2">
      {multiWindows ? (
        multiWindows.map((win) => (
          <RateLimitBar
            key={win.id}
            label={win.label}
            explicitLabel={win.label}
            usedPercent={win.used_percent}
            windowMinutes={win.window_minutes}
            resetsAt={win.resets_at}
          />
        ))
      ) : (
        <>
          {hasPrimary && (
            <RateLimitBar
              label="5h Limit"
              usedPercent={usage.primary_used_percent!}
              windowMinutes={usage.primary_window_minutes}
              resetsAt={usage.primary_resets_at}
            />
          )}
          {hasSecondary && (
            <RateLimitBar
              label="Weekly Limit"
              usedPercent={usage.secondary_used_percent!}
              windowMinutes={usage.secondary_window_minutes}
              resetsAt={usage.secondary_resets_at}
            />
          )}
        </>
      )}
      {usage.credits_balance && (
        <div className="text-xs text-gray-500 dark:text-gray-400">
          Credits: {usage.credits_balance}
        </div>
      )}
    </div>
  );
}
