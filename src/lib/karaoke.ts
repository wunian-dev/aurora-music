/**
 * 歌词动效的时间逻辑
 *
 * 关键实现：
 * 只做时间计算，不碰任何样式。
 *
 * 要解决的两件事：
 *
 * 1. **位置事件是稀疏的。** 后端的 `player:position` 是 250ms 一次，
 *    照它直画，扫色就会一格一格跳。这里的 anchor（锚点）记下「最后一次
 *    真实位置 + 看到它的时刻」，每帧用 `performance.now()` 外推。
 *
 * 2. **每帧 setState 会重渲染整棵树。** 所以填充不走 React，直接写元素的
 *    `clip-path` / `width`。React 只在换行时重渲染一次。
 *
 * 另外两条细节，都是被真实 bug 打磨出来的：
 *
 * - **只有收到新位置才重新锚定。** 暂停、变速时若把锚点重置到当前
 *   `positionMs`，会丢掉已外推的那一段 —— 表现为每次暂停扫色都往回跳。
 * - **字级时间是插值的，不是真词时间。** 本项目 LRC 只有行级时间戳，
 *   所以把一行的时长按字数均分给每个字（`charSpanMs`）。接口形状按词级
 *   时间戳设计，将来接词级数据只需换输入。
 */

/** 扫色进度写到这个 CSS 变量上，样式侧用 `clip-path` / `width` 读它 */
export const FILL_VAR = "--kw-fill";

/** 一个字符的时间跨度（毫秒）。行级 LRC 只能插值，这是唯一的近似。 */
export interface CharSpan {
  /** 在该行内的起止时间，相对于 `lineStartMs` */
  startMs: number;
  endMs: number;
}

/**
 * 把一行的时长按「字符」均分。
 *
 * 只统计**会唱出来的字符**：空格、标点不占时间，否则一句里有两个逗号就会
 * 让扫色忽快忽慢。这条和「会不会发声」是同一个判断 ——
 * 标点留在原地但不参与波形。
 */
const SUNG = /[\p{L}\p{N}\p{Extended_Pictographic}\p{Regional_Indicator}]/u;

/** 一个字：一个字符，加上跟在它后面的组合记号（重音可能是独立码点） */
const LETTER = /\P{M}\p{M}*/gu;

export function splitCharSpans(text: string, durationMs: number): CharSpan[] {
  const segments = text.match(LETTER) ?? [];
  const sungIdx: number[] = [];
  for (let i = 0; i < segments.length; i++) {
    if (SUNG.test(segments[i])) sungIdx.push(i);
  }
  const n = sungIdx.length;
  if (n === 0 || !(durationMs > 0)) {
    return segments.map(() => ({ startMs: 0, endMs: 0 }));
  }
  const step = durationMs / n;
  const spans: CharSpan[] = segments.map(() => ({ startMs: 0, endMs: 0 }));
  // 每个会唱的字占一格；标点继承它前面那个字的结束点，长度为零
  sungIdx.forEach((segIndex, k) => {
    spans[segIndex] = { startMs: step * k, endMs: step * (k + 1) };
  });
  let carry = 0;
  for (let i = 0; i < spans.length; i++) {
    if (spans[i].endMs === 0 && spans[i].startMs === 0) {
      spans[i] = { startMs: carry, endMs: carry };
    } else {
      carry = spans[i].endMs;
    }
  }
  return spans;
}

/**
 * 用**增强 LRC 的逐字时间**构造 span。
 *
 * 和 `splitCharSpans` 的区别：那个按「行时长 ÷ 字数」平分估算，
 * 这个用歌词文件里真实的逐字时间 —— 「一个字拖了 3 秒」能被准确表达，
 * 长音涟漪才能真正落在那个字上。
 *
 * 🔴 两个下标体系要对齐：
 * - 后端的 `wordTimes` 按 **char**（Unicode 标量）下标，
 * - 这里 `LETTER` 按**字素簇**切分（`e` + 组合重音算一个）。
 * 所以不能直接用 `wordTimes[i]`，要先算出每个字素簇的起始 char 下标。
 *
 * `wordTimes` 长度对不上（坏数据）时返回 `null`，调用方回退到平分估算。
 */
export function splitCharSpansFromTimes(
  text: string,
  wordTimes: number[],
  fallbackDurationMs: number
): CharSpan[] | null {
  const segments = text.match(LETTER) ?? [];
  // 每个字素簇首字符在整串里的 char 下标
  const charIndexAt: number[] = [];
  let acc = 0;
  for (const seg of segments) {
    charIndexAt.push(acc);
    // Rust lrc.rs 的 wordTimes 按 Unicode char（码点）计下标；seg.length 是 UTF-16 码元数（emoji 为 2），必须按码点累加
    acc += [...seg].length;
  }
  const totalChars = acc;
  if (totalChars === 0 || wordTimes.length < totalChars) {
    return null;
  }

  // 只保留"会唱"的片段；每个会唱的片段取它首字符的逐字时间
  const sung: number[] = [];
  for (let i = 0; i < segments.length; i++) {
    if (SUNG.test(segments[i])) {
      sung.push(wordTimes[charIndexAt[i]] ?? 0);
    }
  }
  if (sung.length === 0) return null;

  // 顺序必须单调（坏数据里可能出现回退），并且末端用行时长兜底
  for (let i = 1; i < sung.length; i++) {
    if (sung[i] < sung[i - 1]) sung[i] = sung[i - 1];
  }
  const endBound = Math.max(fallbackDurationMs, sung[sung.length - 1] + 200);

  const spans: CharSpan[] = segments.map(() => ({ startMs: 0, endMs: 0 }));
  let k = 0;
  for (let i = 0; i < segments.length; i++) {
    if (!SUNG.test(segments[i])) continue;
    const start = sung[k];
    const next = k + 1 < sung.length ? sung[k + 1] : endBound;
    // 最后一个字至少给 200ms，否则扫色会瞬间跳完
    spans[i] = { startMs: start, endMs: Math.max(next, start + 200) };
    k++;
  }
  // 标点继承前一个字的结束时间（零长度，不参与扫色）
  let carry = 0;
  for (let i = 0; i < spans.length; i++) {
    if (spans[i].startMs === 0 && spans[i].endMs === 0) {
      spans[i] = { startMs: carry, endMs: carry };
    } else {
      carry = spans[i].endMs;
    }
  }
  return spans;
}

/** 把文本切成渲染用的片段（和 `splitCharSpans` 一一对应） */
export function splitChars(text: string): string[] {
  return text.match(LETTER) ?? [];
}

/** 扫描进度 0..1，夹紧；`span` 无效（零长度）时返回 0 */
export function spanRatio(span: CharSpan | undefined, elapsedMs: number): number {
  if (!span) return 0;
  const len = span.endMs - span.startMs;
  if (!(len > 0)) return elapsedMs >= span.startMs ? 1 : 0;
  const r = (elapsedMs - span.startMs) / len;
  return r <= 0 ? 0 : r >= 1 ? 1 : r;
}

/**
 * 播放时钟：在两次真实位置之间外推。
 *
 * `anchor` 是「最后一次权威位置 + 采到它的时刻」。`estimate(now)` 只读锚点，
 * 所以帧循环里调用它不会引起 React 更新。
 *
 * 暂停时 `elapsed` 归零 —— 位置必须停在原地，不能继续往前飘。
 */
export interface PlaybackAnchor {
  positionMs: number;
  atMs: number;
  speed: number;
  playing: boolean;
}

export function makeAnchor(positionMs: number, nowMs: number, speed = 1, playing = false): PlaybackAnchor {
  return { positionMs, atMs: nowMs, speed: speed > 0 ? speed : 1, playing };
}

export function estimatePosition(anchor: PlaybackAnchor, nowMs: number): number {
  const elapsed = anchor.playing ? Math.max(0, nowMs - anchor.atMs) : 0;
  return anchor.positionMs + elapsed * anchor.speed;
}

/**
 * 平滑锚点更新（主界面 rAF 扫色专用）：
 * - 暂停时直接对齐并冻结（不外推）；
 * - 恢复播放 / 偏差超过 maxDriftMs（seek、切歌）时硬重锚，立即对齐；
 * - 正常播放中按 absorb 比例吸收偏差（默认 25%），不每次把位置硬拉回 100ms 轮询采样值，
 *   避免主扫色被周期性「往回拽一下」（一顿一顿的根源之一）。
 */
export function blendAnchor(
  previous: PlaybackAnchor,
  positionMs: number,
  nowMs: number,
  playing: boolean,
  maxDriftMs = 220,
  absorb = 0.25
): PlaybackAnchor {
  const ratio = Math.min(1, Math.max(0, absorb));
  if (!playing) return makeAnchor(positionMs, nowMs, 1, false);
  const predicted = estimatePosition(previous, nowMs);
  if (!previous.playing || Math.abs(positionMs - predicted) > maxDriftMs) {
    return makeAnchor(positionMs, nowMs, 1, true);
  }
  return makeAnchor(predicted + (positionMs - predicted) * ratio, nowMs, 1, true);
}

/**
 * 整行严格匀速扫色比例（0..1）：
 * 扫色分界点在整个行宽上按恒定速度推进（像素速度 = 行宽 / 行时长），
 * 不按字数/能量峰分配每字速度，也绝不回退或停顿（只有夹在 0/1 的整行起点与终点）。
 */
export function uniformSweepRatio(elapsedMs: number, lineDurMs: number): number {
  if (!(lineDurMs > 0)) return elapsedMs > 0 ? 1 : 0;
  const r = elapsedMs / lineDurMs;
  return r <= 0 ? 0 : r >= 1 ? 1 : r;
}

/**
 * 收到一次新的权威位置时更新锚点。
 *
 * `fromEvent` 为 false（只是播放状态或速度变了，位置没变）时，**沿已外推的
 * 值继续**，而不是退回 `positionMs` —— 后者每次暂停/变速都会让扫色倒退最多
 * 一整帧事件间隔。
 */
export function advanceAnchor(
  previous: PlaybackAnchor,
  positionMs: number,
  nowMs: number,
  speed: number,
  playing: boolean,
  fromEvent: boolean
): PlaybackAnchor {
  const carried =
    previous.positionMs +
    (previous.playing ? Math.max(0, nowMs - previous.atMs) * previous.speed : 0);
  return {
    positionMs: fromEvent ? positionMs : carried,
    atMs: nowMs,
    speed: speed > 0 ? speed : 1,
    playing,
  };
}

/**
 * 长音判定（判定规则，与下方 `isHeldNote` 实现一致）：
 *
 * - 非元信息行（文本含 `:` / `：` 的「作词：xxx / 作曲：xxx」跳过）；
 * - 整行时长至少 1000 ms；
 * - 会唱的字（不含标点）平均每个字至少 `HELD_MS_PER_LETTER`（默认 700ms），**无字数上限**。
 */
const HELD_MIN_MS = 1000;
/**
 * 每个字平均至少要占这么久，才算"拖长音"。
 *
 * 这个阈值是唯一判据，**没有字数上限**（曾照搬过一个字数上限
 * `HELD_MAX_LETTERS = 8`，把整句歌词全挡在门外 —— 那套规则建立在
 * 逐字时间戳、一个字一行之上；我们的 LRC 是整句一行，一句 10 个字很常见，
 * 于是长音永远触发不了）。
 *
 * 默认 700ms/字 的来由：正常语速念一句 10 个字大约 3 秒（300ms/字），
 * 真正的拖长音是一两个字占 1-2 秒、或 2~3 个字唱 1.5~2 秒以上（平均 ≥700ms/字）。
 */
export const HELD_MS_PER_LETTER = 700;

/**
 * 长音阈值的可调范围与默认值（设置页用）。
 *
 * 上下限的来由：
 * - **下限 350ms**：正常语速念一个字约 300ms（10 字 3 秒），
 *   再低就会把「普通唱词」判成长音 —— 几乎每个字都抬一下，
 *   视觉上变成一片乱跳，比不动效还糟。
 * - **上限 1400ms**：真正的拖长音通常是 1-2 秒。超过 1.4 秒才算长音，
 *   只有极慢的长音才会触发，大多数歌整首看不到效果（等于关掉了）。
 * - **默认 700ms**：正常语速的 2.3 倍，能把「拖长音」和「正常唱」分开，
 *   实测用户歌库里的长音基本落在 900ms 以上，700 是安全下限。
 */
export const HELD_THRESHOLD_MIN = 350;
export const HELD_THRESHOLD_MAX = 1400;
export const HELD_THRESHOLD_DEFAULT = HELD_MS_PER_LETTER;

export function isHeldNote(text: string, durationMs: number, heldThresholdMs?: number): boolean {
  // 元信息行（作曲：xxx / 作词：xxx）不该有涟漪：它们不被"唱"，
  // 而且时长往往被算得很长，会误触发。
  if (/[:：]/.test(text)) return false;
  const perLetter =
    heldThresholdMs && heldThresholdMs > 0 ? heldThresholdMs : HELD_MS_PER_LETTER;
  const letters = (text.match(LETTER) ?? []).filter((s) => SUNG.test(s)).length;
  if (letters === 0) return false;
  if (!(durationMs >= HELD_MIN_MS)) return false;
  return durationMs >= letters * perLetter;
}

/** 长音涟漪的强度 0..1：刚好够长音才有一点，3 秒以上拉满 */
export function heldStrength(durationMs: number): number {
  return Math.min(1, Math.max(0, (durationMs - 800) / 2700));
}

/** 长音涟漪：每个字母的动画时长与延迟（字形隆起的公式） */
export function heldLetterTiming(
  letterIndex: number,
  letterTotal: number,
  heldMs: number,
  elapsedMs: number,
  speed: number
): { durationMs: number; delayMs: number } {
  const RELEASE_MS = 350;
  const MIN_LETTER_MS = 450;
  const s = speed > 0 ? speed : 1;
  // 填充是匀速扫过整词的，所以一个字词扫到它一半时它就抬起来
  const startMs = (heldMs * (letterIndex + 0.5)) / Math.max(1, letterTotal);
  const durationMs = Math.max(MIN_LETTER_MS, (heldMs - startMs) / s + RELEASE_MS);
  return { durationMs, delayMs: (startMs - elapsedMs) / s };
}

/**
 * 长音涟漪的**每字参数**：给界面直接用。
 *
 * 为什么需要单独一层：`heldLetterTiming` 给的是「动画时长 + 延迟」，
 * 但界面还要知道"这个字该不该抬起来"（标点、空格不该有涟漪）。
 * 这里一次性算好，避免界面里再写一遍判定。
 *
 * 返回 null 表示这一行不是长音，不该有涟漪。
 */
export interface HeldLetterAnim {
  /** 该字在行内的序号（只数"唱出来的"字，标点不算） */
  index: number;
  /** 唱出来的字总数 */
  total: number;
  /** 强度 0..1，用来缩放抬升高度 */
  strength: number;
  /** 每个字的 key（对应的原始字符下标） */
  charIndex: number;
}

/**
 * 用**能量包络**给一行歌词里的每个字分配时间（普通 LRC 场景）。
 *
 * 行的总时长和文字都知道，缺的是"每个字唱了多久"。音频能量能回答。
 *
 * 🔴 核心认识：拖长音时能量**不会中断**，所以不能靠"找静音间隙"切字。
 * 真正可用的是两点：
 *  1. **起音点 onset** —— 每唱出一个新字，能量有上升沿（短音特别明显）
 *  2. **能量连续性** —— 长音段能量平稳、没有新起音，所以那一段**长**
 *
 * 做法：先按 onset 切出能切的边界，剩下的「没有 onset 的长段」**不再细分**
 * —— 它就是给一个字的，那个字自然变长，长音判定才成立。
 * 只有当剩余字数 > 剩余段数时才在段内均分。
 */
export function allocateCharSpansByEnergy(
  charCount: number,
  lineStartMs: number,
  lineEndMs: number,
  env: { rms: number[]; stepMs: number } | null,
  opts?: { onsetRatio?: number; minOnsetGapMs?: number }
): CharSpan[] | null {
  if (charCount <= 0) return null;
  if (!env || env.rms.length === 0 || !(env.stepMs > 0)) return null;
  const dur = lineEndMs - lineStartMs;
  if (!(dur > 0)) return null;

  const step = env.stepMs;
  const from = Math.max(0, Math.floor(lineStartMs / step));
  const to = Math.min(env.rms.length, Math.ceil(lineEndMs / step));
  const seg = env.rms.slice(from, to);
  if (seg.length < 4) return null;

  let peak = 0;
  for (const v of seg) if (v > peak) peak = v;
  if (!(peak > 1e-6)) return null;

  // ---- 1. 找 onset（能量上升沿的局部极大） ----
  const minGap = Math.max(1, Math.round((opts?.minOnsetGapMs ?? 120) / step));
  // 默认 0.05：用真实歌曲扫出来的。
  // 实测「地铁穿过城市的心脏」等 5 句真正在唱的词，onset 检出数与字数对比：
  //   阈值 .05 → 9.4 个（字数 8-10，最接近）
  //   阈值 .10 → 6.2 个（明显偏少）
  //   阈值 .15 → 4.8 个
  //   阈值 .20 → 3.8 个
  // 演唱的能量起伏比想象中细腻（0.08~0.14 之间），阈值高了会漏掉大半字。
  const ratio = opts?.onsetRatio ?? 0.05;
  type Cand = { i: number; w: number };
  const cands: Cand[] = [];
  for (let i = 1; i + 1 < seg.length; i++) {
    const d = seg[i] - seg[i - 1];
    if (!(d > 0)) continue;
    const w = d / peak;
    if (w < ratio) continue;
    // 局部极大：比前后都大（或相等），否则只是上升过程中间的一格
    if (!(seg[i] >= seg[i - 1] && seg[i] >= seg[i + 1])) continue;
    // 太靠近行首的候选和「边界 0」重合，忽略
    if (i < 2) continue;
    const prev = cands[cands.length - 1];
    if (prev && i - prev.i < minGap) {
      if (w > prev.w) {
        prev.i = i;
        prev.w = w;
      }
      continue;
    }
    cands.push({ i, w });
  }

  // ---- 2. 决定切成几段 ----
  // 能切的边界最多就是 onset 数；**不强行凑满 charCount 个边界**，
  // 否则长音段会被硬拆成几个字，长音就永远识别不出来。
  const maxSplits = Math.min(cands.length, charCount - 1);
  const boundaries: number[] = [];
  if (maxSplits > 0) {
    // 取最强的 maxSplits 个，再按时间排序
    const top = [...cands].sort((a, b) => b.w - a.w).slice(0, maxSplits);
    top.sort((a, b) => a.i - b.i);
    for (const c of top) boundaries.push(c.i * step);
  }

  // ---- 3. 边界 → 段 ----
  const edges = [0, ...boundaries.filter((b) => b > 0 && b < dur), dur];
  // 去重（浮点/整数化可能产生相同值）
  const uniq: number[] = [];
  for (const e of edges) {
    if (uniq.length === 0 || e > uniq[uniq.length - 1] + 1) uniq.push(e);
  }
  if (uniq[uniq.length - 1] < dur) uniq.push(dur);
  const segs: { startMs: number; endMs: number }[] = [];
  for (let i = 0; i + 1 < uniq.length; i++) {
    segs.push({ startMs: uniq[i], endMs: uniq[i + 1] });
  }
  if (segs.length === 0) return null;

  // ---- 4. 把字分配到段上 ----
  // 段数 ≤ 字数时：每个段至少分 1 个字，多出来的字全给**最长的那个段**
  // （那就是长音所在）。这样长音段会拿到多个字，其余段各 1 个字。
  if (segs.length >= charCount) {
    // 段比字多（onset 检测太灵敏）：合并相邻最短的段，直到段数 == 字数
    while (segs.length > charCount) {
      let bi = 0;
      let bl = Infinity;
      for (let i = 0; i + 1 < segs.length; i++) {
        const l = segs[i].endMs - segs[i].startMs + (segs[i + 1].endMs - segs[i + 1].startMs);
        if (l < bl) {
          bl = l;
          bi = i;
        }
      }
      segs[bi] = { startMs: segs[bi].startMs, endMs: segs[bi + 1].endMs };
      segs.splice(bi + 1, 1);
    }
    return segs.map((s) => ({ startMs: s.startMs, endMs: s.endMs }));
  }

  // 段数 < 字数：先把每段各分 1 个字，剩余的字给最长段
  // （长音段独占多个字的情况下，这些字均分那一段，但仍比别处长）
  const extra = charCount - segs.length;
  const spans: CharSpan[] = [];
  // 找最长段的下标
  let longest = 0;
  for (let i = 1; i < segs.length; i++) {
    const a = segs[i].endMs - segs[i].startMs;
    const b = segs[longest].endMs - segs[longest].startMs;
    if (a > b) longest = i;
  }
  for (let i = 0; i < segs.length; i++) {
    const s = segs[i];
    if (i === longest && extra > 0) {
      // 这一段要装 1+extra 个字。
      //
      // 🔴 不要均分：长音是**一个**字拖出来的，均分会让两个相邻字
      // 都变成"长音"，涟漪同时抬两个，看着像故障。
      // 真实听力上，拖长音的那个字（通常是最后一个）占据绝大部分时长，
      // 前面的字是快速带过的。所以按 1 : 2 : 4 这样的指数分配，
      // 把时长集中到最后一个字上。
      const n = 1 + extra;
      // 权重 1, 1.6, 2.56, ... 让最后几个字吃掉大部分时长
      const w: number[] = [];
      for (let k = 0; k < n; k++) w.push(Math.pow(1.7, k));
      const sum = w.reduce((a, b) => a + b, 0);
      const len = s.endMs - s.startMs;
      let acc = 0;
      for (let k = 0; k < n; k++) {
        const a = s.startMs + (len * acc) / sum;
        acc += w[k];
        const b = s.startMs + (len * acc) / sum;
        spans.push({ startMs: a, endMs: b });
      }
    } else {
      spans.push({ startMs: s.startMs, endMs: s.endMs });
    }
  }
  return spans;
}

/**
 * 用**已有的 span** 判断哪几个字在拖长音。
 *
 * 相比 `heldAnimation(text, durationMs)`，这个版本不需要"整行平均"：
 * 逐字时间已知，直接看每个字自己的时长。
 *
 * 判定：某个"会唱的字"的 span 长度 ≥ `HELD_MS_PER_LETTER`，且整行时长
 * ≥ `HELD_MIN_MS`（太短的句子不该有涟漪，否则一闪而过反而碍眼）。
 */
export function heldAnimationFromSpans(
  text: string,
  spans: CharSpan[],
  lineDurationMs: number,
  /** 长音阈值（毫秒）。不传则用默认 700ms */
  heldThresholdMs?: number
): HeldLetterAnim[] | null {
  const perLetter =
    heldThresholdMs && heldThresholdMs > 0 ? heldThresholdMs : HELD_MS_PER_LETTER;
  if (!(lineDurationMs >= HELD_MIN_MS)) return null;
  if (/[:：]/.test(text)) return null; // 元信息行

  const anims: HeldLetterAnim[] = [];
  let sungIndex = 0;
  let total = 0;
  for (let i = 0; i < spans.length; i++) {
    if (spans[i].endMs - spans[i].startMs > 0) total++;
  }
  if (total === 0) return null;

  let maxLen = 0;
  for (let i = 0; i < spans.length; i++) {
    const len = spans[i].endMs - spans[i].startMs;
    if (len > maxLen) maxLen = len;
  }
  if (maxLen < perLetter) return null;
  const strength = heldStrength(maxLen);

  // 抬起来的门槛取「绝对阈值」和「最长字的 60%」中的较大者。
  //
  // 🔴 为什么要相对判断：能量切分时长音段常被拆给相邻两个字
  // （前一个字快速带过、后一个字拖住），两个都过 700ms 会**同时抬起**，
  // 看起来像故障。只抬明显更长的那个才符合听感。
  const gate = Math.max(perLetter, maxLen * 0.6);

  for (let i = 0; i < spans.length; i++) {
    const len = spans[i].endMs - spans[i].startMs;
    if (len <= 0) continue;
    if (len >= gate) {
      anims.push({ index: sungIndex, total, strength, charIndex: i });
    }
    sungIndex++;
  }
  return anims.length ? anims : null;
}

export function heldAnimation(
  text: string,
  durationMs: number,
  heldThresholdMs?: number
): HeldLetterAnim[] | null {
  if (!isHeldNote(text, durationMs, heldThresholdMs)) return null;
  const strength = heldStrength(durationMs);
  const anims: HeldLetterAnim[] = [];
  let sungIndex = 0;
  const segments = text.match(LETTER) ?? [];
  // charIndex 与渲染层 splitChars 的片段下标严格对齐（不能用 UTF-16 码元下标）
  const total = segments.filter((s) => SUNG.test(s)).length;
  for (let i = 0; i < segments.length; i++) {
    if (!SUNG.test(segments[i])) continue;
    anims.push({ index: sungIndex, total, strength, charIndex: i });
    sungIndex++;
  }
  return anims.length ? anims : null;
}

// ---------------------------------------------------------------- 逐字长音涟漪（主界面 rAF 帧循环用）

/**
 * 单个长音字的波纹参数（时间均相对行首，单位 ms）：
 * - `centerMs` = 该字真实时间跨度的中点（峰值正好落在拖长音正唱的时段，而不是整行统一泛白）；
 * - `durationMs` 为完整正弦波（0 → 1 → 0）宽度，`startMs = centerMs - durationMs/2`，故峰值时刻 = `startMs + 0.5*durationMs`。
 * 注意与上面 `heldLetterTiming` 区分：那个返回 CSS `animation-delay` 语义，不能直接代入 `(elapsed - delayMs)`。
 */
export interface HeldRippleItem {
  /** 字素簇下标（与 `splitChars(text)` 及渲染层逐字 span 下标一致） */
  charIndex: number;
  /** 在会唱字中的序号（0..sungTotal-1），用于向邻近字扩散波纹 */
  sungIndex: number;
  /** 波峰时刻（相对行首 ms） */
  centerMs: number;
  /** 波纹起点（相对行首 ms） */
  startMs: number;
  /** 波纹完整时长（ms） */
  durationMs: number;
  /** 振幅 0.65..1（保底振幅确保刚达阈值的长音也肉眼可见） */
  amplitude: number;
}

export interface HeldRipplePlan {
  items: HeldRippleItem[];
  /** 长度 = `splitChars(text).length`：每个字素簇对应的「会唱序号」，标点/空格为 -1（不参与涟漪） */
  charSungIndex: number[];
}

/**
 * 计算一行的长音涟漪计划。
 * - 按**单字时长**（传入的 `spans`，可来自增强 LRC wordTimes 或能量包络）找拖长的字，而不是整行平均：
 *   「前 10 字正常唱、最后 1 字拖 2.5s」也能准确命中最后一个字（2.6.7 退化为整行平均导致这种长音不触发）。
 * - 门槛 `max(perLetter, maxLen*0.6)` 避免相邻两字一起抬变成「整段闪烁」。
 */
export function computeHeldRipplePlan(
  text: string,
  spans: CharSpan[],
  lineDurationMs: number,
  heldThresholdMs?: number
): HeldRipplePlan | null {
  const perLetter =
    heldThresholdMs && heldThresholdMs > 0 ? heldThresholdMs : HELD_MS_PER_LETTER;
  if (!(lineDurationMs >= HELD_MIN_MS)) return null;
  if (/[:：]/.test(text)) return null;

  const segments = splitChars(text);
  const charSungIndex: number[] = new Array(segments.length).fill(-1);
  let sungTotal = 0;
  for (let i = 0; i < segments.length; i++) {
    if (SUNG.test(segments[i])) charSungIndex[i] = sungTotal++;
  }
  if (sungTotal === 0 || spans.length < segments.length) return null;

  let maxLen = 0;
  for (let i = 0; i < segments.length; i++) {
    if (charSungIndex[i] < 0) continue;
    const len = spans[i].endMs - spans[i].startMs;
    if (len > maxLen) maxLen = len;
  }
  if (maxLen < perLetter) return null;

  const gate = Math.max(perLetter, maxLen * 0.6);
  const items: HeldRippleItem[] = [];
  for (let i = 0; i < segments.length; i++) {
    const sungIdx = charSungIndex[i];
    if (sungIdx < 0) continue;
    const len = spans[i].endMs - spans[i].startMs;
    if (!(len >= gate)) continue;
    const rawCenter = (spans[i].startMs + spans[i].endMs) / 2;
    const centerMs = Math.min(lineDurationMs * 0.95, Math.max(0, rawCenter));
    const durationMs = Math.min(3200, Math.max(1200, len * 1.4));
    const startMs = centerMs - durationMs / 2;
    const amplitude = 0.65 + 0.35 * heldStrength(len);
    items.push({ charIndex: i, sungIndex: sungIdx, centerMs, startMs, durationMs, amplitude });
  }
  return items.length ? { items, charSungIndex } : null;
}

/**
 * 填充当前帧每个字素簇的涟漪强度（0..1），原地写入 `out`（零分配）。
 * 时间包络 = `sin(πt)`（t 严格按 `(elapsed - startMs)/durationMs` 计算，不再出现 `2*elapsed` 前半段提前归零）；
 * 空间扩散 = 以拖长字为中心的柔和邻字光晕（高斯权重，向左右各扩散约 2~3 字形成「波纹」而非单字闪烁）。
 */
export function fillHeldRippleIntensities(
  plan: HeldRipplePlan,
  out: Float32Array,
  elapsedMs: number
): void {
  const n = Math.min(out.length, plan.charSungIndex.length);
  out.fill(0, 0, n);
  if (!(elapsedMs >= 0)) return;
  const spread2 = 2 * 1.5 * 1.5; // σ=1.5 个会唱字
  for (let ci = 0; ci < n; ci++) {
    const sungIdx = plan.charSungIndex[ci];
    if (sungIdx < 0) continue; // 标点/空格恒为 0
    let best = 0;
    for (const it of plan.items) {
      const d = Math.abs(sungIdx - it.sungIndex);
      if (d > 4) continue; // 4 字以外高斯权重已 <0.03，直接跳过
      const t = (elapsedMs - it.startMs) / Math.max(1, it.durationMs);
      if (t <= 0 || t >= 1) continue;
      const bell = Math.sin(Math.PI * t);
      const spatial = Math.exp(-(d * d) / spread2);
      const v = bell * spatial * it.amplitude;
      if (v > best) best = v;
    }
    out[ci] = best;
  }
}

/** 涟漪强度 → 纯色 color（向白混合提亮；低于阈值返回 transparent，由下层匀速扫色层原样显示） */
export function heldRippleColor(w: number): string {
  if (w < 0.02) return "transparent";
  const mix = Math.min(80, w * 72);
  return `color-mix(in srgb, #ffffff ${mix.toFixed(1)}%, var(--lyric-sung))`;
}
