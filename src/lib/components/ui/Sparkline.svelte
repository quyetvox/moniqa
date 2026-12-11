<script lang="ts">
  import { onDestroy } from "svelte";
  import { theme } from "../../stores/theme.svelte";
  import {
    GpuChartSurface,
    getSeriesPeak,
    type SeriesDataSource,
  } from "../../gpu/chartRenderer";

  interface Props {
    data: SeriesDataSource;
    limit?: number;
    version?: number;
    width?: number;
    height?: number;
    color?: string;
    max?: number;
  }

  let {
    data,
    limit = 30,
    version = 0,
    width = 96,
    height = 24,
    color = "var(--s-cpu)",
    max = 100,
  }: Props = $props();

  let canvasEl = $state<HTMLCanvasElement | null>(null);
  let surface: GpuChartSurface | null = null;

  $effect(() => {
    if (!canvasEl) return;
    // Tiny sparklines (30 points, ~48x22px) stay ultra-lightweight on Canvas 2D (0 VRAM overhead).
    surface = new GpuChartSurface(canvasEl, { preferGpu: false });
    return () => {
      surface?.destroy();
      surface = null;
    };
  });

  $effect(() => {
    // Reactive dependencies: version, theme, dimensions, max, color, limit
    void version;
    void theme.isDark;
    if (!surface) return;

    const effectiveMax = max > 0 ? max : Math.max(getSeriesPeak(data, limit), 1) * 1.15;

    surface.render({
      width,
      height,
      padLeft: 0,
      padRight: 0,
      padTop: 2,
      padBottom: 2,
      yMax: effectiveMax,
      gridLines: [{ yPx: height / 2, color: "var(--line)", dashed: true }],
      series: [{ data, limit, color, fillAlpha: 0.14, lineWidth: 1.25 }],
    });
  });

  onDestroy(() => {
    surface?.destroy();
    surface = null;
  });
</script>

<canvas
  bind:this={canvasEl}
  style="width: {width}px; height: {height}px; contain: strict;"
  class="block shrink-0"
  aria-hidden="true"
></canvas>
