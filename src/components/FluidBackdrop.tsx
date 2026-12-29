/**
 * 歌词区流体背景（T1 试验版）
 * ---------------------------------------------------------------------------
 * ## 这是「分级验证」的第一步，不是最终版
 *
 * 2026-12-11 曾做过完整版并被永久移除，原因是切独占后整个界面点不动。
 * 排查 5 轮未定位到具体触发项，只确认「移除即消失」。
 *
 * 本次按影响度从高到低逐项开关，每一版只改**一个变量**，
 * 用来确切定位到底是哪一项触发了 WebView2 合成器问题。
 *
 * ### 试验矩阵
 *
 * | 编号 | 关掉的项 | 本版状态 |
 * |------|---------|---------|
 * | T1   | `globalCompositeOperation = "lighter"`（改普通 alpha 叠加） | ✅ 本版 |
 * | T2   | `filter: blur` | 保留 |
 * | T3   | `isolation: isolate` | 保留 |
 * | T4   | 离屏缩放策略 | 保留 |
 * | T5   | 色团数量 4 → 2 | 保留 4 个 |
 *
 * 🔴 **T1 的关键改动**：4 个色团之间不再用加法混合（`lighter`），
 *    改为普通 `source-over` + 低透明度叠加。
 *
 *    为什么先试这一项：`lighter` 在 GPU 合成时要求**读回目标像素再相加**，
 *    形成「读-改-写」依赖；而这正是 WebView2 #5721 里
 *    `cc::Scheduler::FinishImplFrame` 自旋等待的典型场景。
 *    `source-over` 是直接写，不需要读回，合成路径简单得多。
 *
 * ## 视觉代价
 *
 * 加法混合会让色团交叠处自然「提亮」，像真实光的叠加。
 * 换成普通叠加后，交叠处只会按 alpha 混合，整体会**偏暗、偏平**。
 * 补偿手段：单色团 alpha 从 0.22 提到 0.32，让单层本身更明显。
 *
 * ## 其余实现与旧版一致
 *
 * - Canvas2D + 0.28x 离屏画布（填充率降到 8%）
 * - 4 个色团走李萨如轨迹（双正弦不同频率，路径不快速闭合）
 * - 颜色从封面 4×4 像素网格平均采样转 HSL
 * - 低频驱动：band[0]/band[1] 最大值，上升快(0.55)下降慢(0.08)
 */

import { useEffect, useRef } from "react";
import { native } from "@/lib/native";
import { cn } from "@/lib/utils";

interface Props {
  /** 封面 URL。色团颜色从这里取；为空时用主题色兜底 */
  coverUrl?: string | null;
  /** 是否在播放。暂停时停 RAF，不空转 */
  playing: boolean;
  /** 强度 20~100，映射到整体不透明度 */
  intensity?: number;
  className?: string;
}

/**
 * 离屏画布缩放比。0.28 意味着只渲染 7.8% 的像素，再由 CSS 拉伸。
 * 2026-12-24：提到 0.42 —— 低分辨率放大带来的边缘阶梯感（「生硬」的一部分）
 * 在 0.28 时能看出来；0.42 仍只有 17.6% 像素，成本很低但过渡明显更细腻。
 */
const SCALE = 0.42;

/** 色团数量。T5 就是把它改成 2 */
const BLOBS = 4;

/**
 * 单个色团中心的 alpha。
 *
 * 🔴 这个值随混合模式一起变过几次，改之前先看这里：
 *
 *   · 旧版用 `lighter`（加法混合）：0.22 就够，叠交处会自己累加到很亮；
 *   · T1 改 `source-over` 后提到 0.32 —— 实测偏淡，像水彩晕开；
 *   · 再提到 0.42 —— 厚度感出来了，但用户觉得「亮了一点点」，微调到 0.37。
 *
 * 0.37 ≈ 0.42 的 88%，是「只降一点点」的量级：
 * 肉眼能感觉到柔和了一点，但不会退回 0.32 那种发白的状态。
 * 如果还想再柔，调到 0.34 左右；低于 0.3 就会重新变得没厚度。
 */
const BLOB_ALPHA = 0.37;

interface Blob {
  /** HSL 色相 */
  h: number;
  s: number;
  l: number;
  /** 半径占画布短边的比例 */
  radius: number;
  /** 李萨如轨迹的 4 个参数：两个轴的频率与相位 */
  fx: number;
  fy: number;
  px: number;
  py: number;
  /** 各自的相位偏移，避免同步移动 */
  drift: number;
}

/** 从封面取 4 个代表色 → HSL。太灰/太黑的点丢掉，否则流体发脏 */
type ColorTriple = Pick<Blob, "h" | "s" | "l">;

/** 两个色相之间的最短距离（0~180） */
function hueDist(a: number, b: number): number {
  const d = Math.abs(a - b) % 360;
  return d > 180 ? 360 - d : d;
}

/**
 * 从封面取 4 个**互不相同**的代表色。
 *
 * ## 🔴 为什么不是逐像素取
 *
 * 旧实现把 4×4 画布的 16 个像素逐个转 HSL，再按顺序取前 4 个。
 * 这有两个致命问题（用户实测「只有一种颜色」）：
 *
 *   ① 4×4 缩放本身就是「色块平均」，相邻像素往往极其接近；
 *   ② 取前 4 个 = 取左上角那一小块，深色封面 16 格里可能 12 格都是同一种紫。
 *
 * 结果 4 个色团全是同一个色相，看起来就是「只有一种颜色」。
 *
 * ## 现在的做法
 *
 *   ① **按网格分块求平均**，每格出 1 个色（而不是每像素 1 个色）；
 *   ② **色相去重**：与已选色相差 < 28° 视为重复，跳过；
 *   ③ 去重后不足 4 个 → 按色相环**均匀补齐**，保证视觉上一定是多色；
 *   ④ 饱和度做下限保护（≥ 0.35），避免灰封面取出一堆脏色。
 */
function pickColors(coverUrl: string): Promise<ColorTriple[]> {
  return new Promise((resolve) => {
    const img = new Image();
    img.crossOrigin = "anonymous";
    img.onload = () => {
      try {
        const N = 4;
        const c = document.createElement("canvas");
        c.width = N;
        c.height = N;
        const g = c.getContext("2d", { willReadFrequently: true });
        if (!g) throw new Error("no 2d ctx");
        g.drawImage(img, 0, 0, N, N);

        // 每格就是一个像素 —— 但这里按「格」遍历，不是按字节偏移逐样本处理。
        // 4×4 的画布每个像素已代表原图一大块区域的平均色。
        const px = g.getImageData(0, 0, N, N).data;
        const cells: ColorTriple[] = [];
        for (let y = 0; y < N; y++) {
          for (let x = 0; x < N; x++) {
            const i = (y * N + x) * 4;
            const r = px[i] / 255;
            const gg = px[i + 1] / 255;
            const b = px[i + 2] / 255;
            const max = Math.max(r, gg, b);
            const min = Math.min(r, gg, b);
            const l = (max + min) / 2;
            const d = max - min;

            // 丢掉接近纯黑/纯白、以及几乎无彩度的格子（封面留白、阴影、黑边）
            if (l < 0.14 || l > 0.94 || d < 0.08) continue;

            const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
            let h: number;
            if (max === r) h = ((gg - b) / d) % 6;
            else if (max === gg) h = (b - r) / d + 2;
            else h = (r - gg) / d + 4;
            h *= 60;
            if (h < 0) h += 360;

            cells.push({
              h,
              // 饱和度做下限保护：灰封面取出的低饱和色会让流体发脏
              s: Math.min(1, Math.max(0.42, s * 1.25)),
              // 🔴 亮度区间（0.36~0.62）比上一版（0.44~0.68）整体压低：
              //    source-over 叠加不会自己提亮，色相太亮在浅色玻璃上就"化"了，
              //    压暗后每个色团才有「实心」的厚度感。
              l: Math.min(0.62, Math.max(0.36, l)),
            });
          }
        }

        // ---- 去重：色相接近的只留一个 ----
        const HUE_GAP = 28;
        const uniq: ColorTriple[] = [];
        for (const cell of cells) {
          if (uniq.every((u) => hueDist(u.h, cell.h) >= HUE_GAP)) uniq.push(cell);
          if (uniq.length >= BLOBS) break;
        }

        // ---- 不够就按色相环均匀补齐 ----
        //
        // 🔴 这里踩过一次坑：旧写法是
        //      const h = (base.h + step * (uniq.length + 1)) % 360
        //    而 base 取的是「最后一个已选色」，于是每补一个都相对前一个再偏 90°，
        //    累计后第 3、4 个会绕回来落在同一个色相上（实测 350° 和 350°），
        //    视觉上还是「两个同色」。必须让补齐色**相对基准色**按固定间隔分布。
        if (uniq.length < BLOBS) {
          // 基准：已有色的平均色相（比"取最后一个"更稳）
          const baseH =
            uniq.length > 0
              ? (() => {
                  // 色相必须做圆周向量平均：350° 与 10° 的均值是 0°，不是 180°
                  let sx = 0, sy = 0;
                  for (const u of uniq) {
                    const rad = (u.h * Math.PI) / 180;
                    sx += Math.cos(rad);
                    sy += Math.sin(rad);
                  }
                  return ((Math.atan2(sy, sx) * 180) / Math.PI + 360) % 360;
                })()
              : 250;
          const baseS = uniq.length > 0 ? uniq[uniq.length - 1].s : 0.6;
          const baseL = uniq.length > 0 ? uniq[uniq.length - 1].l : 0.55;
          const step = 360 / BLOBS;

          // 补齐色的候选偏移：先试 90/180/270，再试 45/135/225/315。
          // 后者能填进已有色之间更大的空隙，观感更均匀。
          for (const mul of [1, 3, 2, 0.5, 1.5, 2.5, 3.5]) {
            if (uniq.length >= BLOBS) break;
            const h = (baseH + step * mul) % 360;
            // 仍然要做一次去重 —— 候选和已有色太近就跳过，换下一个偏移
            if (uniq.every((u) => hueDist(u.h, h) >= HUE_GAP)) {
              uniq.push({ h, s: Math.max(0.42, baseS * 0.9), l: baseL });
            }
          }

          // 极端保险：万一上面的候选全被拒（理论上不可能），强行按等分补满。
          // 宁可色相不来自封面，也不能交出 4 个同色 —— 那就是用户看到的 bug。
          let k = 0;
          while (uniq.length < BLOBS && k < 12) {
            uniq.push({
              h: (baseH + step * k + step * 0.5) % 360,
              s: Math.max(0.45, baseS * 0.85),
              l: baseL,
            });
            k++;
          }
        }

        resolve(uniq.slice(0, BLOBS));
      } catch {
        resolve([]);
      }
    };
    img.onerror = () => resolve([]);
    img.src = coverUrl;
  });
}

/** 封面取不到时的兜底色。四个色相拉开 60° 以上，保证肉眼能看出是多色 */
const FALLBACK = [
  { h: 252, s: 0.64, l: 0.58 }, // 主题紫
  { h: 200, s: 0.58, l: 0.56 }, // 冷青
  { h: 292, s: 0.52, l: 0.52 }, // 品红偏紫
  { h: 168, s: 0.46, l: 0.54 }, // 青绿
];

export function FluidBackdrop({ coverUrl, playing, intensity = 100, className }: Props) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const playingRef = useRef(playing);
  playingRef.current = playing;
  const wakeRef = useRef<() => void>(() => {});

  // 播放/暂停切换时唤醒循环（暂停时画完最后一帧稳定画面后自动停 rAF）
  useEffect(() => {
    wakeRef.current();
  }, [playing]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    let w = 0;
    let h = 0;
    let raf = 0;
    let running = false;
    let alive = true;

    /** 色团配置。初始用兜底色，封面取色完成后替换 */
    let blobs: Blob[] = FALLBACK.map((c, i) => ({
      ...c,
      radius: 0.42 + (i % 3) * 0.08,
      // 🔴 2026-12-24 顺滑优化：原来 fx 0.13~0.24Hz（4~7 秒一圈）太快，
      //    肉眼能看出"一圈一圈"的僵硬感。降到 0.05~0.1Hz（10~20 秒一圈），
      //    更像缓慢游动的流体，而不是一直在转的风扇。
      fx: 0.052 + i * 0.014,
      fy: 0.061 + i * 0.011,
      px: (i * Math.PI) / 2,
      py: (i * Math.PI) / 3,
      drift: i * 1.7,
    }));

    const resize = () => {
      const rect = canvas.getBoundingClientRect();
      if (rect.width < 2 || rect.height < 2) return;
      // 低分辨率离屏：只渲染 28%，放大交给 GPU
      w = Math.max(1, Math.floor(rect.width * SCALE));
      h = Math.max(1, Math.floor(rect.height * SCALE));
      canvas.width = w;
      canvas.height = h;
      // 尺寸变化会清空画布，暂停态也要重画一帧
      wakeRef.current();
    };
    resize();
    const ro = new ResizeObserver(resize);
    ro.observe(canvas);

    /** 低频能量平滑值。上升快、下降慢，避免色团跳动 */
    let energy = 0;
    const unsubSpectrum = native.onSpectrum((frame) => {
      const a = frame.bands[0] ?? 0;
      const b = frame.bands[1] ?? 0;
      const v = Math.max(a, b);
      const k = v > energy ? 0.55 : 0.08;
      energy += (v - energy) * k;
    });

    const t0 = performance.now();
    let lastDraw = 0;

    /**
     * 顺滑优化（2026-12-24）：
     * - 位置用「缓入缓出」的相位重映射：sin(π·u) 式平滑，避免
     *   纯 sin 轨迹在两端自动减速、中点突然加速造成的「一顿一窜」感。
     * - 能量只让半径 + 中心做微幅呼吸，不做位移突变。
     * - 色值切换：封面取色完成后 800ms 内线性过渡（不再瞬间跳色）。
     */
    /** 目标色（取色完成后写入），draw 里按 T 插值到当前色 */
    let targetColors: ColorTriple[] | null = null;
    /** 颜色过渡进度 0..1 */
    let colorMix = 1;
    /** 过渡起始时的「基准色」快照：插值要基于基准 + 进度算，不能每帧对当前值累加（会过冲） */
    let mixFrom: ColorTriple[] | null = null;
    const COLOR_MIX_MS = 800;

    let hueSatValue = 1;
    const readHueSat = () => {
      const v = getComputedStyle(document.documentElement).getPropertyValue("--hue-sat").trim();
      const n = Number(v);
      return Number.isFinite(n) && v !== "" ? n : 1;
    };
    hueSatValue = readHueSat();
    const themeMo = new MutationObserver(() => { hueSatValue = readHueSat(); });
    themeMo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-accent", "class", "style"] });

    const draw = (now: number) => {
      if (!alive || !running) return;
      // 🔴 铁律：draw 内只能有唯一一处 requestAnimationFrame(draw) 调用点（见 tools/check-raf.mjs）。
      //    曾在顶部和节流分支各排一次 → 落入节流分支的回调按 2^n 指数翻倍，几秒内吃光数 GB 内存并卡死主线程。
      let settled = false;
      frame: {
        // 🔴 不做 4fps（250ms）幻灯片：色团轨迹频率只有 0.05~0.1Hz（10~20s 一圈），
        //    播放时 30fps（30ms 阈值，119Hz 屏稳定每 4 帧一画）足够连续；
        //    暂停时按文件头既定设计「画完最后一帧后停 RAF，不空转」（避免画布
        //    更新持续触发上方玻璃卡 backdrop-blur 重算）。
        const minInterval = playingRef.current ? 30 : 80;
        if (now - lastDraw < minInterval || w <= 0 || h <= 0) break frame;
        const dt = Math.min(100, now - lastDraw || 16); // 帧间隔（ms），供过渡用
        lastDraw = now;
        const t = (now - t0) / 1000;

      // 颜色过渡推进（封面取色完成后）：基准色 + easeOutCubic 进度插值，绝不累加
      if (targetColors && mixFrom && colorMix < 1) {
        colorMix = Math.min(1, colorMix + dt / COLOR_MIX_MS);
        const k = 1 - (1 - colorMix) ** 3; // easeOutCubic
        blobs = blobs.map((b, i) => {
          const from = mixFrom![i % mixFrom!.length];
          const tc = targetColors![i % targetColors!.length];
          const dh = ((tc.h - from.h + 540) % 360) - 180; // 色相最短弧
          return {
            ...b,
            h: from.h + dh * k,
            s: from.s + (tc.s - from.s) * k,
            l: from.l + (tc.l - from.l) * k,
          };
        });
      }

      // 🔴 T1 唯一改动点：这里**不再设置 globalCompositeOperation = "lighter"**。
      //    默认就是 source-over。每次绘制前显式重置，防止别处改过残留。
      ctx.globalCompositeOperation = "source-over";
      ctx.clearRect(0, 0, w, h);

      const short = Math.min(w, h);
      const boost = 1 + energy * 0.16; // 能量影响 ±16% 半径，克制

      // 饱和度倍率：只在主题属性变化时重读 getComputedStyle（见 themeMo），不每帧读
      const satMul = hueSatValue;

      for (const b of blobs) {
        //    中间变快，观感是「停一下 → 窜一段」。
        //    现在用 smooth(u) = u - sin(2πu)/(2π)（经典 eased 波形），
        //    速度分布更均匀，游动感连续。
        const ux = (t * b.fx) % 1;
        const uy = (t * b.fy) % 1;
        const ex = ux - Math.sin(2 * Math.PI * ux) / (2 * Math.PI);
        const ey = uy - Math.sin(2 * Math.PI * uy) / (2 * Math.PI);
        // 能量带来的「呼吸」：中心轻微向画布中心收缩/外扩 3%
        const breath = 1 + energy * 0.03 * Math.sin(t * 0.9 + b.drift);
        const cx = w * (0.5 + 0.34 * Math.sin(ex * 2 * Math.PI + b.px) * breath);
        const cy = h * (0.5 + 0.3 * Math.cos(ey * 2 * Math.PI + b.py) + 0.06 * Math.sin(t * 0.3 + b.drift));
        const r = short * b.radius * boost;

        const grad = ctx.createRadialGradient(cx, cy, 0, cx, cy, r);
        const sat = b.s * 100 * (Number.isFinite(satMul) ? satMul : 1);
        grad.addColorStop(0, `hsla(${b.h}, ${sat}%, ${b.l * 100}%, ${BLOB_ALPHA})`);
        // 中段衰减不要太快：0.45 会让色团中心瞬间塌成透明，
        // 4 个叠一起就只剩一片灰白（T1 首版的实测观感）。
        grad.addColorStop(0.5, `hsla(${b.h}, ${sat}%, ${b.l * 100}%, ${BLOB_ALPHA * 0.62})`);
        grad.addColorStop(1, `hsla(${b.h}, ${sat}%, ${b.l * 100}%, 0)`);
        ctx.fillStyle = grad;
        ctx.beginPath();
        ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.fill();
      }

        // 暂停且封面色过渡已完成 → 已画出稳定最后一帧，停止 rAF 不再空转
        if (!playingRef.current && colorMix >= 1) settled = true;
      }
      if (settled || !alive || !running) {
        running = false;
        raf = 0;
        return;
      }
      raf = requestAnimationFrame(draw);
    };
    const startLoop = () => {
      if (running || !alive) return;
      running = true;
      lastDraw = 0;
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(draw);
    };
    const stopLoop = () => {
      running = false;
      cancelAnimationFrame(raf);
    };
    wakeRef.current = startLoop;
    const unsubActivity = native.onActivity((active) => {
      if (active) startLoop();
      else stopLoop();
    });
    startLoop();

    // 封面取色是异步的：完成后写入目标色，由 draw 做 800ms 平滑过渡（不瞬间跳色）
    if (coverUrl) {
      void pickColors(coverUrl).then((colors) => {
        if (!alive || colors.length === 0) return;
        // 快照当前色作为插值基准（防止基于被逐帧改写的 blobs 累加过冲）
        mixFrom = blobs.map((b) => ({ h: b.h, s: b.s, l: b.l }));
        targetColors = colors;
        colorMix = 0;
        wakeRef.current();
      });
    }

    return () => {
      alive = false;
      wakeRef.current = () => {};
      stopLoop();
      unsubActivity();
      ro.disconnect();
      themeMo.disconnect();
      unsubSpectrum();
    };
  }, [coverUrl]);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      className={cn(
        // 🔴 必须 pointer-events-none：这只是装饰背景，绝不能拦点击。
        //    这是 2026-12-11 写进项目铁律的第 5 条。
        "pointer-events-none absolute inset-0 h-full w-full",
        className
      )}
      style={{
        opacity: Math.max(0.2, Math.min(1, intensity / 100)),
        // 🔴 保留 isolation（T3 才动它），防止内部合成层外溢影响父级
        isolation: "isolate",
      }}
    />
  );
}
