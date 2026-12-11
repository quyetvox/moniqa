<script lang="ts">
  import { onDestroy } from "svelte";
  import { theme } from "../../stores/theme.svelte";
  import { formatTimeShort } from "../../utils/format";
  import {
    GpuChartSurface,
    getSeriesLength,
    getSeriesPeak,
    getSeriesValue,
    type SeriesDataSource,
  } from "../../gpu/chartRenderer";

  export interface ChartSeries {
    id: string;
    label: string;
    data: SeriesDataSource;
    color: string;
    formatValue?: (v: number) => string;
  }

  interface Props {
    series: ChartSeries[];
    timestamps?: SeriesDataSource;
    limit?: number;
    version?: number;
    height?: number;
    yMax?: number; // 0 = auto scale
    yTicks?: number;
    timeLabel?: string;
    paused?: boolean;
    formatY?: (v: number) => string;
  }

  let {
    series,
    timestamps = [],
    limit = 60,
    version = 0,
    height = 200,
    yMax = 100,
    yTicks = 4,
    timeLabel = "60s",
    paused = false,
    formatY = (v: number) => `${Math.round(v)}%`,
  }: Props = $props();

  let containerEl = $state<HTMLDivElement | null>(null);
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  let width = $state(600);
  let hoverIdx = $state<number | null>(null);
  let surface: GpuChartSurface | null = null;

  $effect(() => {
    if (!containerEl) return;
    const ro = new ResizeObserver((entries) => {
      for (const entry of entries) {
        if (entry.contentRect.width > 0) {
          width = Math.floor(entry.contentRect.width);
        }
      }
    });
    ro.observe(containerEl);
    return () => ro.disconnect();
  });

  $effect(() => {
    if (!canvasEl) return;
    surface = new GpuChartSurface(canvasEl, { preferGpu: true });
    return () => {
      surface?.destroy();
      surface = null;
    };
  });

  const padLeft = 44;
  const padRight = 10;
  const padTop = 10;
  const padBottom = 22;

  let plotW = $derived(Math.max(width - padLeft - padRight, 40));
  let plotH = $derived(Math.max(height - padTop - padBottom, 40));

  let maxLen = $derived.by(() => {
    void version;
    let m = 0;
    for (const s of series) {
      const len = getSeriesLength(s.data, limit);
      if (len > m) m = len;
    }
    return m;
  });

  let effectiveYMax = $derived.by(() => {
    void version;
    if (yMax > 0) return yMax;
    let peak = 0;
    for (const s of series) {
      const p = getSeriesPeak(s.data, limit);
      if (p > peak) peak = p;
    }
    return peak > 0 ? peak * 1.15 : 100;
  });

  let yGridValues = $derived(
    Array.from({ length: yTicks + 1 }, (_, i) => (effectiveYMax / yTicks) * i)
  );

  let hoverX = $derived.by(() => {
    if (hoverIdx === null || maxLen < 2) return null;
    return padLeft + (hoverIdx / (maxLen - 1)) * plotW;
  });

  $effect(() => {
    void version;
    void theme.isDark;
    if (!surface) return;

    const gridLines = yGridValues.map((val) => ({
      yPx: padTop + plotH - (val / effectiveYMax) * plotH,
      color: "var(--line)",
    }));

    surface.render({
      width,
      height,
      padLeft,
      padRight,
      padTop,
      padBottom,
      yMax: effectiveYMax,
      gridLines,
      hoverX,
      hoverColor: "var(--text-3)",
      series: series.map((s) => ({
        data: s.data,
        limit,
        color: s.color,
        fillAlpha: 0.11,
        lineWidth: 1.5,
      })),
    });
  });

  function handleMouseMove(e: MouseEvent) {
    if (maxLen < 2 || !containerEl) return;
    const rect = containerEl.getBoundingClientRect();
    const relX = e.clientX - rect.left - padLeft;
    if (relX < 0 || relX > plotW) {
      hoverIdx = null;
      return;
    }
    const idx = Math.round((relX / plotW) * (maxLen - 1));
    hoverIdx = Math.max(0, Math.min(idx, maxLen - 1));
  }

  onDestroy(() => {
    surface?.destroy();
    surface = null;
  });
</script>

<div
  bind:this={containerEl}
  class="relative w-full select-none {paused ? 'opacity-75' : ''}"
  style="height: {height}px; contain: layout style;"
  onmousemove={handleMouseMove}
  onmouseleave={() => (hoverIdx = null)}
  role="img"
  aria-label="Resource usage chart"
>
  <!-- GPU-accelerated WebGL2 (with Canvas 2D fallback) plot layer -->
  <canvas
    bind:this={canvasEl}
    class="block absolute inset-0 pointer-events-none"
    style="width: {width}px; height: {height}px;"
  ></canvas>

  <!-- Crisp native HTML axis labels -->
  {#each yGridValues as val}
    {@const y = padTop + plotH - (val / effectiveYMax) * plotH}
    <span
      class="pointer-events-none absolute font-num text-[10px] text-right leading-none"
      style="left: 0; width: {padLeft - 6}px; top: {y - 5}px; color: var(--text-3);"
    >
      {formatY(val)}
    </span>
  {/each}

  <span
    class="pointer-events-none absolute font-num text-[10px] leading-none"
    style="left: {padLeft}px; bottom: 4px; color: var(--text-3);"
  >
    -{timeLabel}
  </span>
  <span
    class="pointer-events-none absolute font-num text-[10px] leading-none"
    style="right: {padRight}px; bottom: 4px; color: var(--text-3);"
  >
    now
  </span>

  <!-- Hover dots -->
  {#if hoverIdx !== null && hoverX !== null && maxLen >= 2}
    {#each series as s (s.id)}
      {#if hoverIdx < getSeriesLength(s.data, limit)}
        {@const rawVal = getSeriesValue(s.data, limit, hoverIdx)}
        {@const val = Math.max(0, Math.min(rawVal, effectiveYMax))}
        {@const cy = padTop + plotH - (val / effectiveYMax) * plotH}
        <span
          class="pointer-events-none absolute w-2 h-2 rounded-full"
          style="
            left: {hoverX - 4}px;
            top: {cy - 4}px;
            background: {s.color};
            border: 1.5px solid var(--bg-1);
          "
        ></span>
      {/if}
    {/each}

    <!-- Hover Tooltip -->
    {@const hoverTs = hoverIdx < getSeriesLength(timestamps, limit) ? getSeriesValue(timestamps, limit, hoverIdx) : 0}
    <div
      class="pointer-events-none absolute top-2 z-10 px-2.5 py-1.5 text-[11px] font-num"
      style="
        left: {hoverX > width * 0.65 ? Math.max(8, hoverX - 150) : Math.min(width - 155, hoverX + 10)}px;
        background: var(--bg-1);
        border: 1px solid var(--line-strong);
        border-radius: var(--radius);
        box-shadow: 0 4px 12px rgba(0, 0, 0, 0.18);
      "
    >
      {#if hoverTs > 0}
        <div class="text-[10px] mb-1" style="color: var(--text-3);">
          {formatTimeShort(hoverTs)}
        </div>
      {/if}
      <div class="space-y-0.5">
        {#each series as s (s.id)}
          {#if hoverIdx < getSeriesLength(s.data, limit)}
            {@const v = getSeriesValue(s.data, limit, hoverIdx)}
            <div class="flex items-center justify-between gap-3">
              <span class="flex items-center gap-1.5" style="color: var(--text-2);">
                <span class="w-2 h-2 rounded-full" style="background: {s.color};"></span>
                {s.label}
              </span>
              <span class="font-semibold" style="color: var(--text-1);">
                {s.formatValue ? s.formatValue(v) : `${v.toFixed(1)}%`}
              </span>
            </div>
          {/if}
        {/each}
      </div>
    </div>
  {/if}
</div>
