/**
 * 原生播放引擎的前端门面
 *
 * Rust 侧的解码线程有自己的时钟（真正在播到哪），前端不能靠 `setInterval`
 * 猜。这个模块做三件事：
 *
 * 1. **轮询位置**：每 100ms 拉一次 `native_position`，对外用 `onTick` 分发。
 *    和旧的 Web Audio 路径接口一致，所以 `store/player.ts` 不用改结构。
 * 2. **接 `player:spectrum` 事件**：这是 Rust 侧 FFT 算完发出来的，
 *    带真 `delay_ms`。按 `delay_ms` 排队，到点才交给可视化。
 * 3. **音量/EQ 透传**：界面与 Rust DSP 都是 6 段（`BAND_COUNT = 6`），直接透传；
 *    仅在收到旧版 10 段数据时用 `foldGains10` 折叠（它自带 6 段幂等保护）。
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, type NativeStatus } from "@/lib/api";
import { foldGains10 } from "@/lib/audio";

type TickListener = (
  positionMs: number,
  durationMs: number,
  playing: boolean,
  ended?: boolean
) => void;

export interface SpectrumFrame {
  bands: number[];
  /** 这帧还要多久才被听到（毫秒）。解码领先输出时才有值。 */
  delayMs: number;
}

/** 6 段中心频率，和 Rust 侧 `BAND_FREQS` 一致 */
export const NATIVE_BANDS_HZ = [60, 150, 400, 1000, 2400, 15000];

/**
 * 「引擎尚未就绪」的统一判断。
 *
 * 后端在 `Engine::send` / `swap_output` 里返回这两句之一。
 * 它们表达的是"还没建好 / 刚被拆掉"，属于**正常的瞬时状态**，
 * 不是故障 —— 刷新页面、切换独占、重建输出时都会短暂出现。
 *
 * 🔴 以前这里直接 rethrow，错误冒到 `window.unhandledrejection`，
 *    被 main.tsx 的诊断钩子整屏渲染成「Promise 未捕获」（实测红屏，
 *    用户报告时间 2026-12-12 18:24，日志实证 `[99.937s] pause 失败: 解码线程未启动`）。
 *    这类错误重试也没意义（下一次 start 会自动建），所以静默丢弃是正确的。
 *    真正的失败（设备被占、格式不支持）仍然照常 throw。
 */
function isEngineNotReady(e: unknown): boolean {
  const msg = typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
  return msg.includes("解码线程未启动") || msg.includes("解码线程已退出");
}

class NativeEngine {
  private tickListeners = new Set<TickListener>();
  private spectrumListeners = new Set<(f: SpectrumFrame) => void>();
  private pollTimer = 0;
  /** 看门狗定时器（700ms）。必须存句柄，否则 dispose 清不掉 → 泄漏 + 重复 IPC */
  private watchdogTimer = 0;
  private unlisten: UnlistenFn | null = null;
  /** 设备掉线事件订阅句柄（单独存，dispose 时一起清） */
  private unlistenDeviceLost: UnlistenFn | null = null;
  private lastDuration = 0;
  private started = false;
  private pendingSpectrum: { due: number; bands: number[] }[] = [];
  private spectrumTimer = 0;
  /** 主窗当前是否可见且未最小化（隐藏到托盘 / 最小化时停频谱 FFT 与前端动画） */
  private windowActive = true;
  private activityListeners = new Set<(active: boolean) => void>();
  private spectrumLifecycleBound = false;
  /** 后端最近一次「确认写成功」的开关值（非乐观缓存：只有 IPC resolve 后才更新；失败/未知为 null） */
  private spectrumConfirmedBackend: boolean | null = null;
  /** 当前期望同步给后端的开关值（由 syncSpectrumPower 每次重算） */
  private spectrumDesired = false;
  /** 在途同步链（同一时刻最多一条 nativeSetSpectrum IPC 在跑，完成后自动收敛到最新 desired） */
  private spectrumInFlight = false;
  /** 失败重试定时器（800ms 后自动重试，不等用户切窗口） */
  private spectrumRetryTimer = 0;
  /** 上次成功写入后端的时间戳，供 5s 兜底校对节流 */
  private spectrumLastSyncAt = 0;
  private visibilityTimer = 0;
  private unlistenResize: UnlistenFn | null = null;
  /** 最近一次 start 的参数，重建时复用 */
  private lastOptions = {
    device: null as string | null,
    matchSourceRate: false,
    sourceRate: undefined as number | undefined,
    exclusive: undefined as boolean | undefined,
  };
  private lastKnownPosition = 0;
  private lastKnownPlaying = false;
  private lastPath: string | null = null;
  /** 后端是否报告过 running=true */
  private engineReady = false;
  /** 上次重建的时间（毫秒），用于熔断 */
  private lastRebuildAt = 0;
  private rebuildCount = 0;

  /**
   * 🔴 独占「抖动风暴」窗口（重建熔断）。
   *
   * 部分板载声卡（实测 Realtek）在 WASAPI 独占抢占后**立刻重置设备**，
   * 于是每次重新进入独占又触发一次重置 → 重建 → 又被重置 → 无限抖动。
   * 用户听到的就是「2 秒一段循环」。
   *
   * 判据：`EXCLUSIVE_FLAP_THRESHOLD = 3` 次设备丢失，
   * 落在 `EXCLUSIVE_FLAP_WINDOW = 12s` 窗口内 → 判定为抖动，
   * **抑制本次会话的独占**，退回共享模式（还能正常听歌），
   * 而不是继续抢设备把整机音频拖垮。
   *
   * 注意与 `lastRebuildAt` 的分工：
   *   · `lastRebuildAt` 是「节流」—— 10s 内最多重建 1 次，防误判；
   *   · 本窗口是「熔断」—— 短时间内抖太多次，说明设备真的不合作，
   *     直接放弃独占，不再重试。
   */
  private flapStamps: number[] = [];
  /** 本会话已因抖动风暴抑制独占（不再自动重试，直到用户手动开） */
  private exclusiveSuppressed = false;
  /**
   * 重建进行中。
   *
   * P1 之后「设备掉线事件」和「看门狗轮询」是两条独立通路，
   * 它们几乎同时发现同一个掉线（事件先到，轮询 700ms 后跟上）。
   * 没有这个标志，后者要靠 10s 节流挡住 —— 能挡住，但会写一条
   * 「跳过重建」的日志，用户看日志会误以为出了问题。
   * 有它就静默返回，日志干净。
   */
  private rebuilding = false;
  /**
   * 用户最后一次手动 seek 的时间戳。
   * 重建恢复位置时，如果这个时间晚于「重建开始」，说明用户在重建/断开期间
   * 自己拖过进度条 —— 以用户的为准，不要把他拽回旧位置。
   */
  private lastUserSeekAt = 0;
  private lastUserSeekPos = 0;
  /** 独占是否生效（由 nativeStart / nativeSetExclusive 的返回记录） */
  private exclusiveEngaged = false;
  private lastSyncedExclusive: boolean | null = null;
  private lastExclusiveStatus: NativeStatus | null = null;

  async start(options: {
    device?: string | null;
    matchSourceRate?: boolean;
    sourceRate?: number;
    exclusive?: boolean;
    /** false = 切歌路径，重建后不要恢复旧曲位置（由 playFile 装载新曲） */
    resume?: boolean;
  } = {}): Promise<NativeStatus> {
    this.lastOptions = {
      device: options.device ?? null,
      matchSourceRate: options.matchSourceRate ?? false,
      sourceRate: options.sourceRate,
      exclusive: options.exclusive,
    };
    // 轮询必须在**任何 await 之前**建立。
    // 之前它写在 await api.nativeStart() 之后：start 一旦抛错，
    // 后面的代码全部不执行 → 轮询永不启动 → 位置永远显示 00:00、
    // 频谱永远是空的。而引擎其实在正常出声（日志可证），
    // 于是变成"有声音但界面完全不动"。
    this.ensurePolling();
    return api.nativeStart(
      options.device ?? null,
      options.matchSourceRate ?? false,
      options.sourceRate,
      options.exclusive,
      options.resume
    ).then((st) => {
      this.engineReady = st.running;
      this.exclusiveEngaged = st.exclusive_engaged;
      return st;
    });
  }

  /**
   * 把设置里持久化的独占开关同步给后端。
   * 后端那个标志是内存态，重启即丢。
   *
   * 🔴 必须 on 和 off 都同步。
   * 之前这里写着 `if (!on) return` —— 关闭状态从没推给后端，
   * 于是「关掉开关，引擎仍按独占跑」；新开会话时更明显：
   * 设置里是 false，后端残留 true，界面和实际完全反着。
   */
  syncExclusiveFromSettings(on: boolean) {
    this.lastOptions.exclusive = on;
    // 幂等去重：设置值未变时直接复用上次同步结果，避免重复 IPC / 重复日志
    if (this.lastSyncedExclusive === on && this.lastExclusiveStatus) {
      return Promise.resolve(this.lastExclusiveStatus);
    }
    return api.nativeSetExclusive(on).then((st) => {
      this.exclusiveEngaged = st.exclusive_engaged;
      this.engineReady = st.running;
      this.lastSyncedExclusive = on;
      this.lastExclusiveStatus = st;
      void api.nativeLog(
        `同步独占开关=${on ? "on" : "off"} · 生效=${st.exclusive_engaged}`
      ).catch(() => {});
      return st;
    });
  }


  /** 引擎当前是否处于可用运行状态（以最近一次 start/playFile/nativeStatus/nativePosition 结果为准） */
  isRunning() {
    return this.engineReady;
  }

  /** 建立轮询与频谱订阅（幂等） */
  ensurePolling() {
    if (this.started) return;
    this.started = true;
    this.startPolling();
    void this.subscribeSpectrum();
    void this.subscribeDeviceLost();
  }

  /**
   * 🔴 P1：设备掉线的**事件驱动**重建（比轮询快最多 700ms）。
   *
   * 后端 `exclusive.rs` 在写设备失败（`AUDCLNT_E_DEVICE_INVALIDATED` 等）
   * 时置 `alive=false` 并立刻发这个事件。没有它的话，只能靠 700ms 一次的
   * 看门狗轮询发现 —— 掉线到重建之间用户是完全无声的，多等一拍就多一段空白。
   *
   * 重建本身走的还是 `rebuild()`：那里有节流（10s 1 次）和
   * P0 的抖动风暴熔断（12s 3 次即抑制独占），所以这里可以放心直接调。
   */
  private async subscribeDeviceLost() {
    this.unlistenDeviceLost?.();
    this.unlistenDeviceLost = await listen<string>("player:device-lost", (e) => {
      void api
        .nativeLog(`收到设备掉线事件：${e.payload}，立即重建`)
        .catch(() => undefined);
      // P0 熔断：抖太多次就先放弃独占，别再抢设备
      if (this.recordExclusiveFlap()) {
        this.exclusiveSuppressed = true;
        void api
          .nativeLog("独占抖动风暴（事件路径）：12 秒内 3 次，退回共享模式")
          .catch(() => undefined);
        this.setExclusive(false)
          .then(() => this.refreshStatus())
          .catch(() => undefined);
        return;
      }
      void this.rebuild();
    });
  }

  private startPolling() {
    window.clearInterval(this.pollTimer);
    let lastServed = -1;
    // 帧停滞起始时刻（performance.now()），0 表示当前帧数在走。
    // 用真实墙钟时长而非「次数」判定：音频回调每 ~60ms 才递增 frames_served，
    // 若定时器/IPC 响应集中返回（几毫秒内连到多条），按次数会毫秒级误触发重建。
    let stuckSince = 0;
    // 看门狗 nativeDiag 防重入：上一轮未完成前不发起下一轮，杜绝请求积压后集中回包。
    let diagPolling = false;
    // 独占恢复中标志，避免同一时刻发起多次重建
    let recoveringExclusive = false;
    // 防重入：上一轮位置/播完查询未完成前不发起下一轮，避免 IPC 慢时请求堆积、
    // 消费式的 `native_ended` 被乱序或重复消费。
    let polling = false;
    this.pollTimer = window.setInterval(() => {
      if (polling) return;
      polling = true;
      void api
        .nativePosition()
        .then(async (res) => {
          // 🔴 不能用 `res[2]`（playing）做 nativeEnded 的前置条件：
          // 后端自然播完时是「playing=false、ended=true」同时成立（decoder EOF 分支先置
          // playing=false 再置 ended=true），用 playing 过滤会把 100% 的自然播完事件漏掉，
          // 导致所有循环模式都在结尾停住。后端只在自然 EOF 置 ended，手动暂停不会置它，
          // 且消费式 swap 保证只消费一次，因此无锁直接查即可。
          const ended = res ? await api.nativeEnded().catch(() => false) : false;
          if (!res) {
            this.engineReady = false;
            return;
          }
          this.engineReady = true;
          const [pos, dur, playing] = res;
          if (dur > 0) this.lastDuration = dur;
          this.lastKnownPosition = pos;
          this.lastKnownPlaying = playing;
          this.tickListeners.forEach((cb) => cb(pos, this.lastDuration, playing, ended));
        })
        .catch(() => {})
        .finally(() => {
          polling = false;
        });
    }, 100);

    // 看门狗：声称在播，但输出流一帧都没送出去 → 重建一次。
    // 这是「点了播放没声音、切一首才好」的自动兜底：
    // cpal 在部分设备上会返回一个"成功"但实际没启动的流。
    // 🔴 必须先 clearInterval：否则重复调用会挂多个看门狗，叠加重建。
    window.clearInterval(this.watchdogTimer);
    this.watchdogTimer = window.setInterval(() => {
      if (diagPolling) return;
      diagPolling = true;
      void api
        .nativeDiag()
        .then((d) => {
          if (this.rebuilding) {
            lastServed = -1;
            stuckSince = 0;
            return;
          }
          if (!d.playing) {
            lastServed = -1;
            stuckSince = 0;
            return;
          }
          // 独占模式：**只看 alive，不看帧数**。
          //
          // 之前的教训是帧数恒为 0 导致无限重建；现在帧数统一读
          // `flags.frames_out`（共享/独占都累加），但为了稳妥仍然
          // 不用帧数判断独占，只用 `alive`：
          // 设备被撤销（AUDCLNT_E_DEVICE_INVALIDATED）时后端会置
          // alive=false，这时才重建一次把设备抢回来。
          if (this.exclusiveEngaged) {
            if (d.alive) {
              lastServed = -1;
              stuckSince = 0;
              return;
            }
            // 已被抑制：不再尝试独占，直接当共享模式处理。
            // 少了这一句，`exclusiveEngaged` 还是 true，
            // 看门狗会每 700ms 重复走一遍"发现失效 → 抑制"的分支，刷屏且无效。
            if (this.exclusiveSuppressed) {
              lastServed = -1;
              stuckSince = 0;
              return;
            }
            // 🔴 抖动风暴熔断（P0）。
            //    设备在 12s 内丢了 3 次以上 → 这不是偶发故障，
            //    是「抢到独占就被重置」的死循环（Realtek 板载常见）。
            //    继续抢只会让整机音频反复中断，用户听到「2 秒一段循环」。
            //    此时放弃独占、退回共享模式 —— 音质略降，但能正常听完一整首。
            if (this.recordExclusiveFlap()) {
              this.exclusiveSuppressed = true;
              recoveringExclusive = false;
              void api.nativeLog(
                "独占抖动风暴：12 秒内设备丢失 3 次，已抑制独占并退回共享模式（可在设置里手动重开）"
              );
              this.setExclusive(false)
                .then(() => this.refreshStatus())
                .catch((e) => void api.nativeLog(`退回共享失败: ${e}`));
              return;
            }
            if (!recoveringExclusive) {
              recoveringExclusive = true;
              void api.nativeLog("独占输出已失效，尝试重建");
              this.setExclusive(true)
                .then(() => {
                  // 后端是后台线程重建的，立即返回的是"切换前"的状态。
                  // 等 2.5 秒（重建 + 重新装载）后再刷新一次真实状态。
                  window.setTimeout(() => {
                    void this.refreshStatus();
                  }, 2500);
                })
                .catch((e) => void api.nativeLog(`重建独占失败: ${e}`))
                .finally(() => {
                  recoveringExclusive = false;
                });
            }
            return;
          }
          if (d.frames_served === lastServed) {
            const nowPerf = performance.now();
            if (stuckSince === 0) {
              stuckSince = nowPerf;
            } else if (nowPerf - stuckSince >= 2100) {
              const stuckMs = Math.round(nowPerf - stuckSince);
              stuckSince = 0;
              void api.nativeLog(
                `看门狗触发：帧 ${d.frames_served} 持续停滞 ${stuckMs}ms / 错误 ${d.errors} / 存活 ${d.alive} / 设备 ${d.device} / 位置 ${d.position_ms} / playing ${d.playing}，开始重建`
              );
              void this.rebuild();
            }
          } else {
            stuckSince = 0;
          }
          lastServed = d.frames_served;
        })
        .catch(() => {})
        .finally(() => {
          diagPolling = false;
        });
    }, 700);
  }

  /**
   * 记录一次独占抖动，返回是否**触顶**（应当抑制独占）。
   *
   * 关键点：`THRESHOLD = 3` 次落在 `WINDOW = 12s` 内即判定抖动。
   * 落在窗口外的时间戳会被清掉重新计数 —— 判定的是「短时间内反复」，
   * 不是「历史累计」，偶发一两次掉线不该被永久惩罚。
   */
  private recordExclusiveFlap(): boolean {
    const THRESHOLD = 3;
    const WINDOW = 12_000;
    const now = Date.now();
    this.flapStamps = this.flapStamps.filter((t) => now - t < WINDOW);
    this.flapStamps.push(now);
    if (this.flapStamps.length < THRESHOLD) return false;
    this.flapStamps = [];
    return true;
  }

  /** 重建输出流并恢复到当前位置（看门狗与用户手动恢复都走这里） */
  async rebuild() {
    // 重建熔断：10 秒内最多重建 1 次。
    // 没有这道闸，看门狗一旦误判就会无限重建 ——
    // 每次重建都会重新装载 + 重新 seek，用户听到的是"2 秒一段循环"。
    const now = Date.now();
    // P1 之后「设备掉线事件」和「看门狗轮询」是两条独立通路，
    // 几乎同时发现同一次掉线。已在重建就让路，避免重复装载 + 重复 seek。
    if (this.rebuilding) return;
    if (now - this.lastRebuildAt < 10_000) {
      void api.nativeLog(
        `看门狗跳过重建（${Math.round((now - this.lastRebuildAt) / 1000)}s 前刚重建过）`
      );
      return;
    }
    this.rebuildCount += 1;

    const opts = this.lastOptions;
    // 注意：不提前固化 wasPlaying —— 重建要耗时 1~3 秒，用户可能中途点了暂停/播放。
    // 结束时统一读取实时的 this.lastKnownPlaying（play/pause 会立即更新它），
    // 避免重建结束后把用户刚按下的「暂停」又强制 nativePlay() 回来。
    /**
     * 🔴 P2：重建恢复位置 —— **用户在重建期间拖过就以用户的为准**。
     *
     * 场景：设备突然掉线 → 看门狗发现 → 重建要 2.5 秒。
     * 这 2.5 秒里界面还能拖进度条，用户以为控制生效了。
     * 若一律用 `lastKnownPosition`（掉线那一刻的旧位置），
     * 重建完成会把他拽回掉线前 —— 看起来就是"拖了没用"。
     *
     * 判据：`lastUserSeekAt` 晚于本次重建开始 → 用 `lastUserSeekPos`。
     * 这对应 `ParkedSession.seeked` 那个字段的语义。
     *
     * ⚠️ 必须在 `nativeStart` **之后**再算，不能提前：
     *    重建本身要 2.5 秒，用户完全可能在这 2.5 秒中途才拖。
     *    提前算就漏掉这半段，正好是最常见的场景。
     */
    const pickPosition = () => {
      if (this.lastUserSeekAt >= now) {
        void api.nativeLog(
          `重建期间用户拖动到 ${this.lastUserSeekPos}ms，以用户位置为准（原位置 ${this.lastKnownPosition}ms）`
        );
        return this.lastUserSeekPos;
      }
      return this.lastKnownPosition;
    };

    this.rebuilding = true;
    this.lastRebuildAt = now;
    try {
      await api.nativeStop();
      // resume=false：位置恢复由本函数下面的 nativeSeek(pos) 统一负责，
      // 不让后端 restore_after_rebuild 再恢复一次旧曲位置（会双重 seek）。
      // exclusive 显式带上当前目标独占值：旧版传 undefined 会把刚同步的独占开关丢掉。
      const st = await api.nativeStart(
        opts.device,
        opts.matchSourceRate,
        opts.sourceRate,
        opts.exclusive ?? this.exclusiveEngaged,
        false
      );
      this.exclusiveEngaged = st.exclusive_engaged;
      this.engineReady = st.running;
      // 到这里重建已完成，此时才决定用哪个位置
      const pos = pickPosition();
      void api.nativeLog(
        `重建完成：running=${st.running} device=${st.device} rate=${st.sample_rate} fmt=${st.sample_format}，恢复到 ${pos}ms`
      );
      // 重建后必须重新装载文件，否则解码线程没有内容可解
      if (this.lastPath) await api.nativeLoad(this.lastPath);
      if (pos > 0) await api.nativeSeek(pos);
      // nativeLoad 后端语义会进入播放态：按重建完成时的最新用户意图恢复播放或暂停
      if (this.lastKnownPlaying) await api.nativePlay();
      else await api.nativePause();
    } catch (e) {
      void api.nativeLog(`重建失败：${e}`);
    } finally {
      this.rebuilding = false;
    }
  }

  private async subscribeSpectrum() {
    // 幂等：重复调用（dev 模式 StrictMode 双跑 effect）时必须先解绑旧的，
    // 否则会挂上两个 listener → 频谱事件被处理两遍，dev 下明显变卡。
    this.unlisten?.();
    this.unlisten = null;
    this.unlisten = await listen<{ bands: number[]; delay_ms: number }>(
      "player:spectrum",
      (e) => {
        const now = performance.now();
        const due = now + (e.payload.delay_ms ?? 0);
        // 比队尾还早 → 说明刚 seek / 换歌，旧帧作废
        while (
          this.pendingSpectrum.length &&
          this.pendingSpectrum[this.pendingSpectrum.length - 1].due > due
        ) {
          this.pendingSpectrum.pop();
        }
        this.pendingSpectrum.push({ due, bands: e.payload.bands });
        if (this.pendingSpectrum.length > 120) this.pendingSpectrum.shift();
      }
    );
    // 到点派发定时器由 syncSpectrumPower() 按需启停，不再常驻 16ms 空转
    this.bindSpectrumLifecycle();
    this.syncSpectrumPower();
  }

  /**
   * 按需控制频谱链路的功耗，不改任何音频 / EQ 逻辑：
   * - 后端 `spectrum_on` 只在「主窗可见且存在频谱订阅者」时开启；
   *   隐藏到托盘 / 最小化 / 切到无频谱订阅者的页面时，解码线程直接跳过 FFT 与事件推送。
   * - 前端的 16ms 到点派发定时器同步启停；关闭时清空队列，避免恢复可见瞬间补喷旧帧。
   */
  private bindSpectrumLifecycle() {
    if (
      this.spectrumLifecycleBound ||
      typeof window === "undefined" ||
      typeof document === "undefined" ||
      typeof document.addEventListener !== "function" ||
      typeof window.addEventListener !== "function"
    ) {
      return;
    }
    this.spectrumLifecycleBound = true;
    const onVis = () => {
      if (document.visibilityState === "hidden") {
        this.applyWindowActive(false);
      } else {
        void this.refreshWindowActive();
      }
    };
    const onFocus = () => {
      void this.refreshWindowActive();
    };
    document.addEventListener("visibilitychange", onVis);
    window.addEventListener("focus", onFocus);
    // 兜底同步（0.5 次 IPC/秒）：防个别系统最小化未触发 visibilitychange
    window.clearInterval(this.visibilityTimer);
    this.visibilityTimer = window.setInterval(() => {
      void this.refreshWindowActive();
    }, 2000);
    let alive = true;
    let offResize: (() => void) | null = null;
    try {
      void getCurrentWindow()
        .onResized(() => void this.refreshWindowActive())
        .then((fn) => {
          if (alive) offResize = fn;
          else fn();
        })
        .catch(() => {});
    } catch {
      // 非 Tauri 环境（自检 / 预览）忽略
    }
    this.unlistenResize = () => {
      alive = false;
      offResize?.();
      document.removeEventListener("visibilitychange", onVis);
      window.removeEventListener("focus", onFocus);
    };
  }

  private async refreshWindowActive(): Promise<void> {
    if (typeof document === "undefined") return;
    const docVisible = document.visibilityState === "visible";
    let min = false;
    try {
      min = await getCurrentWindow().isMinimized();
    } catch {
      min = false;
    }
    this.applyWindowActive(docVisible && !min);
    // 兜底校对：即使 windowActive 未翻转（applyWindowActive 提前 return），也调一次
    // syncSpectrumPower（内部有 5s 间隔节流，不会每次都发 IPC），保证任何意外失同步都能自愈。
    this.syncSpectrumPower();
  }

  private applyWindowActive(active: boolean) {
    if (active === this.windowActive) return;
    this.windowActive = active;
    if (typeof document !== "undefined" && document.documentElement) {
      document.documentElement.classList.toggle("win-suspended", !active);
    }
    this.activityListeners.forEach((cb) => cb(active));
    this.syncSpectrumPower();
  }

  onActivity(cb: (active: boolean) => void) {
    this.activityListeners.add(cb);
    cb(this.windowActive);
    return () => {
      this.activityListeners.delete(cb);
    };
  }

  private syncSpectrumPower() {
    if (typeof window === "undefined") return;
    const want = this.windowActive && this.spectrumListeners.size > 0;
    if (want && !this.spectrumTimer) {
      this.spectrumTimer = window.setInterval(() => {
        const now = performance.now();
        while (this.pendingSpectrum.length && this.pendingSpectrum[0].due <= now) {
          const frame = this.pendingSpectrum.shift()!;
          this.spectrumListeners.forEach((cb) => cb({ bands: frame.bands, delayMs: 0 }));
        }
      }, 16);
    } else if (!want && this.spectrumTimer) {
      window.clearInterval(this.spectrumTimer);
      this.spectrumTimer = 0;
      this.pendingSpectrum = [];
    }
    this.spectrumDesired = want;
    this.kickSpectrumSync();
  }

  /**
   * 把 `spectrumDesired` 收敛同步到后端（2026-12-30 方案 A 前端加固）。
   *
   * 配合后端「同步命令 + 全局无锁原子写」，这里再做三层前端保险：
   *   ① 确认值缓存：只有 IPC resolve 后才把 `spectrumConfirmedBackend` 更新为已发送值，
   *      绝不「发出去就当成已生效」（旧实现乐观置缓存正是永久失同步的温床）。
   *   ② 单在途 + 自动收敛：同一时刻最多一条 IPC 在途；在途期间 desired 若又翻转，
   *      完成后 .finally 里发现与确认值不同会立即补发最新值，不会丢最后一次变更。
   *   ③ 失败自动重试 + 5 秒兜底校对：失败后 800ms 定时重试；正常态每 5s 由
   *      refreshWindowActive 驱动一次兜底重写，即使外部因素改动了后端状态也能自愈。
   */
  private kickSpectrumSync() {
    if (typeof api.nativeSetSpectrum !== "function") return;
    // 已有在途请求：无需重复发，完成后 finally 会自动检查 desired 是否已变
    if (this.spectrumInFlight) return;

    const want = this.spectrumDesired;
    const mismatch = this.spectrumConfirmedBackend !== want;
    const stale =
      this.spectrumLastSyncAt > 0 &&
      Date.now() - this.spectrumLastSyncAt >= 5000 &&
      !this.spectrumRetryTimer;
    if (!mismatch && !stale) return;

    // 立即发送时取消待执行的重试定时器（本条就是重试/同步）
    if (this.spectrumRetryTimer) {
      window.clearTimeout(this.spectrumRetryTimer);
      this.spectrumRetryTimer = 0;
    }

    this.spectrumInFlight = true;
    let p: Promise<void>;
    try {
      p = Promise.resolve(api.nativeSetSpectrum(want));
    } catch {
      p = Promise.reject(new Error("nativeSetSpectrum threw"));
    }
    void p
      .then(() => {
        this.spectrumConfirmedBackend = want;
        this.spectrumLastSyncAt = Date.now();
      })
      .catch(() => {
        // 失败：确认值置 null，并挂 800ms 自动重试（不立即在 finally 里死循环重发）
        this.spectrumConfirmedBackend = null;
        if (!this.spectrumRetryTimer) {
          this.spectrumRetryTimer = window.setTimeout(() => {
            this.spectrumRetryTimer = 0;
            this.kickSpectrumSync();
          }, 800);
        }
      })
      .finally(() => {
        this.spectrumInFlight = false;
        // 发送期间 desired 又变了 → 立即补发最新值（失败重试场景因已有 retryTimer 守卫不会在此狂刷）
        if (this.spectrumConfirmedBackend !== this.spectrumDesired && !this.spectrumRetryTimer) {
          this.kickSpectrumSync();
        }
      });
  }

  onTick(cb: TickListener) {
    this.tickListeners.add(cb);
    return () => {
      this.tickListeners.delete(cb);
    };
  }

  /**
   * 引擎最近一次上报的播放位置（毫秒）。
   *
   * 与 store 里的 `position` 不同：store 那份是**节流后**的 UI 值
   * （变化不足 60ms 不写），用它判断"是否卡住"会误报。
   * 这里直接给 100ms 轮询拿到的原始值，适合做健康检查。
   */
  getKnownPosition() {
    return this.lastKnownPosition;
  }

  /**
   * 引擎最近一次上报的时长（毫秒）。0 表示**还没有可用的曲目**。
   *
   * 用途：区分「引擎正在重建/切歌」与「真的卡住」。
   * 切歌与设备重开期间 `lastDuration` 会被清零（见 `playFile`），
   * 此时 `pos` 恒为 0 是**正常现象**（采样率协商要 2-8 秒），
   * 不能据此判定"听不到声音"。
   */
  getKnownDuration() {
    return this.lastDuration;
  }

  onSpectrum(cb: (f: SpectrumFrame) => void) {
    this.bindSpectrumLifecycle();
    this.spectrumListeners.add(cb);
    this.syncSpectrumPower();
    return () => {
      this.spectrumListeners.delete(cb);
      this.syncSpectrumPower();
    };
  }

  load(path: string) {
    this.lastPath = path;
    return api.nativeLoad(path).catch((e) => {
      if (isEngineNotReady(e)) return;
      throw e;
    });
  }

  /** 引擎当前实际装载（最后一次成功投递）的文件路径；用于核对「界面当前曲目 == 引擎装载曲目」 */
  getLoadedPath(): string | null {
    return this.lastPath;
  }

  /** 装载并立即起播（一次 IPC，按 LoadAndPlay） */
  playFile(path: string) {
    const prevPath = this.lastPath;
    this.lastPath = path;
    this.lastKnownPlaying = true;
    // 🔴 切歌 = 全新曲目，位置状态必须清零。
    // 这些字段是「当前曲目内」的语义：一旦残留上一首的末尾位置，
    // 任何一次重建（device-lost / 看门狗）都会把新歌 seek 到旧末尾，
    // 用户听到的就是「新歌唱一两句就跳走」。轮询 100ms 后会写回真实值。
    this.lastKnownPosition = 0;
    this.lastUserSeekAt = 0;
    this.lastUserSeekPos = 0;
    // F2：时长也要清。上一首 dur 残留时，切歌窗口内 dur>0 用的是旧值，
    // 新曲位置的 clamp / atTail 判断都会被它带偏。
    this.lastDuration = 0;
    void api.nativeLog(`playFile 切歌：位置/时长状态归零 → ${path.split(/[\\/]/).pop() ?? path}`);
    return api.nativePlayFile(path).then(
      (r) => {
        this.engineReady = true;
        return r;
      },
      (e) => {
      this.lastKnownPlaying = false;
      // 起播失败回滚 lastPath：避免看门狗后续 rebuild 按失败的不存在路径去重开文件
      this.lastPath = prevPath;
      if (isEngineNotReady(e)) {
        // 🔴 这里不能只 return —— playIndex 会以为装载成功，
        //    store 里 playing 保持 true，界面显示"在播"但引擎是空的
        //    （进度条不动、点暂停走暂停分支）。必须明确告诉调用方"没装上"，
        //    让它把 playing 复原并提示用户重试。
        throw new Error("引擎正在重建，请再点一次播放");
      }
      throw e;
      }
    );
  }

  play() {
    this.lastKnownPlaying = true;
    return api.nativePlay().catch((e) => {
      if (isEngineNotReady(e)) return;
      void api.nativeLog(`play 失败: ${e}`);
      throw e;
    });
  }

  pause() {
    this.lastKnownPlaying = false;
    return api.nativePause().catch((e) => {
      if (isEngineNotReady(e)) return;
      void api.nativeLog(`pause 失败: ${e}`);
      throw e;
    });
  }

  seek(ms: number) {
    // Rust 侧是 `native_seek(ms: u64)`，Tauri 会拒绝浮点数。
    // 进度条算出来的是 `ratio * duration`，天生带小数，必须在这里取整。
    // 之前没取整 → 每次 seek 都报 "invalid type: floating point"，
    // 而错误被吞掉 → 表现成"拖了松手就回原位、声音不跳"。
    const at = Math.max(0, Math.round(ms));
    // 🔴 记下「用户主动拖到哪」。
    //    重建恢复位置时如果这个时间晚于重建开始，说明用户在掉线/重建期间
    //    自己拖过进度 —— 以用户的为准（P2，按 `seeked` 标记）。
    //    没有这个标记，用户拖到 2:30、恰好赶上重建，会被拽回 1:10。
    this.lastUserSeekAt = Date.now();
    this.lastUserSeekPos = at;
    return api.nativeSeek(at).catch((e) => {
      if (isEngineNotReady(e)) return;
      throw e;
    });
  }

  setVolume(percent: number) {
    return api.nativeSetVolume(Math.max(0, Math.min(100, percent)) / 100);
  }

  /** 下发 6 段 EQ 增益（已折叠的 6 段原样透传，旧 10 段才折叠），旁路由 enabled 控制 */
  setEq(enabled: boolean, gains: number[]) {
    // 诊断：记录 IPC 往返耗时。用户反馈"切换音效延迟几秒才生效"，
    // 需要确认慢在 IPC 排队，还是慢在别处。
    const t0 = performance.now();
    return api.nativeSetEq(enabled, foldGains10(gains)).then((r) => {
      const ms = performance.now() - t0;
      if (ms > 120) {
        void api.nativeLog(`⚠ setEq 耗时 ${ms.toFixed(0)}ms (enabled=${enabled})`).catch(() => undefined);
      }
      return r;
    });
  }

  setSpectrumEnabled(on: boolean) {
    return api.nativeSetSpectrum(on);
  }

  get status() {
    return api.nativeStatus();
  }

  get devices() {
    return api.nativeDevices();
  }

  setExclusive(on: boolean) {
    this.lastOptions.exclusive = on;
    return api.nativeSetExclusive(on).then((st) => {
      this.exclusiveEngaged = st.exclusive_engaged;
      this.engineReady = st.running;
      this.lastSyncedExclusive = on;
      this.lastExclusiveStatus = st;
      return st;
    });
  }

  /**
   * 用户手动重开独占时调用：清掉「抖动风暴」的抑制状态，允许再试。
   *
   * 为什么要显式清：抑制是**会话级**的，判据是「这台设备刚才抖了三次」。
   * 用户可能换了设备、插了 DAC、重启了声卡驱动 —— 情况已经不同，
   * 不该因为十几秒前的历史就永久禁用独占。
   * 自动重连路径**不调用**这个方法，否则抑制就形同虚设。
   */
  clearExclusiveSuppression() {
    this.exclusiveSuppressed = false;
    this.flapStamps = [];
  }

  /** 当前是否因抖动风暴被抑制独占（UI 可据此提示用户） */
  get isExclusiveSuppressed() {
    return this.exclusiveSuppressed;
  }

  /** 把诊断信息写进后端日志文件 */
  log(msg: string) {
    return api.nativeLog(msg).catch(() => {});
  }

  /** 设置动态处理链（次声/动态低频/激励/压缩/加宽/混响） */
  setDynamics(stages: Record<string, unknown>) {
    const t0 = performance.now();
    return api.nativeSetDynamics(stages).then((r) => {
      const ms = performance.now() - t0;
      if (ms > 120) {
        void api.nativeLog(`⚠ setDynamics 耗时 ${ms.toFixed(0)}ms`).catch(() => undefined);
      }
      return r;
    });
  }

  /** 主动刷新一次引擎状态（只读查询，不再借 `nativeStart` 顺带重建设备） */
  async refreshStatus(): Promise<NativeStatus | null> {
    try {
      const st = await api.nativeStatus();
      this.exclusiveEngaged = st.exclusive_engaged;
      this.engineReady = st.running;
      return st;
    } catch {
      return null;
    }
  }

  /** 查音频文件的源采样率（Hz），"跟随采样率"要用 */
  probeRate(path: string) {
    return api.nativeProbeRate(path);
  }

  /** 是否已播到自然结尾（后端权威判断：EOF + ring 播空） */
  ended() {
    return api.nativeEnded();
  }

  /** 读文件真实时长（毫秒），用于库中 duration 为 0 时兜底 */
  durationOf(path: string) {
    return api.nativeDurationOf(path);
  }

  dispose() {
    window.clearInterval(this.pollTimer);
    window.clearInterval(this.spectrumTimer);
    this.spectrumTimer = 0;
    window.clearInterval(this.watchdogTimer);
    window.clearInterval(this.visibilityTimer);
    if (this.spectrumRetryTimer) {
      window.clearTimeout(this.spectrumRetryTimer);
      this.spectrumRetryTimer = 0;
    }
    this.spectrumInFlight = false;
    this.spectrumLifecycleBound = false;
    this.unlistenResize?.();
    this.unlistenResize = null;
    this.spectrumLifecycleBound = false;
    this.unlisten?.();
    this.unlisten = null;
    this.unlistenDeviceLost?.();
    this.unlistenDeviceLost = null;
  }
}

/**
 * HMR 安全单例：dev 下本模块热更新时复用同一个 NativeEngine 实例（保留订阅者、
 * 播放状态与在跑定时器，只把原型切到新类实现），避免 HMR 产生第二个实例同时轮询
 * nativePosition / nativeEnded 或重复发频谱开关。
 */
export const native: NativeEngine = (() => {
  const hot = (import.meta as unknown as {
    hot?: { data: Record<string, unknown> };
  }).hot;
  const prev = hot?.data?.nativeInstance as NativeEngine | undefined;
  if (prev) {
    Object.setPrototypeOf(prev, NativeEngine.prototype);
    return prev;
  }
  const inst = new NativeEngine();
  if (hot?.data) hot.data.nativeInstance = inst;
  return inst;
})();
