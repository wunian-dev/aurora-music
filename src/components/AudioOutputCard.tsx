import { AnimatePresence, motion } from "framer-motion";
import { useCallback, useEffect, useRef, useState } from "react";
import { Ban, Check, ChevronDown, HardDrive, Speaker, TriangleAlert } from "lucide-react";
import { api, type DeviceInfo, type NativeStatus } from "@/lib/api";
import { useSettings } from "@/store/settings";
import { cn } from "@/lib/utils";
import { native } from "@/lib/native";
import { usePlayer } from "@/store/player";
import { toast } from "@/store/toast";

/**
 * 音频输出设置：设备 / 独占 / 采样率跟随 / 比特完美指示
 *
 * 四项的分工：
 * - **设备**：换到别的输出（电视音箱、USB DAC…）
 * - **独占**：绕开 Windows 混音器，唯一能比特完美的路径
 * - **跟随采样率**：让设备按歌曲自己的采样率开流，避免重采样
 * - **比特完美**：只读指示，四条全满足才亮
 *
 * 状态是「请求」与「生效」两个独立量：用户开了独占但设备拒绝时，
 * 开关仍显示开，下面会明确写出为什么没生效 —— 不静默降级。
 */
export function AudioOutputCard() {
  const settings = useSettings();
  const [status, setStatus] = useState<NativeStatus | null>(null);
  const [devices, setDevices] = useState<DeviceInfo[]>([]);
  const [busy, setBusy] = useState(false);

  const wantExclusive = Boolean(settings.get("exclusiveOutput", false));
  const matchRate = Boolean(settings.get("matchSourceRate", false));
  const device = String(settings.get("outputDevice", "") ?? "");

  // 用 ref 读 busy，避免把 busy 塞进 refresh 的依赖里导致轮询重建
  const busyRef = useRef(false);
  busyRef.current = busy;
  // 用户最近一次拨开关的时间：之后 3 秒内不做「以后端为准」的自愈。
  // 拨动到后端真正生效有延迟（重建要 0.3-0.5 秒），
  // 这期间若用旧的后端状态覆盖，用户的点击会被「弹回去」。
  const lastToggleAt = useRef(0);
  /** 不一致日志去重（避免每次轮询都打一条） */
  const mismatchLogged = useRef(false);

  const refresh = useCallback(() => {
    void api.nativeStatus()
      .then((st) => {
        setStatus(st);
        // 🔴 自愈：后端记录的「请求独占」和本地设置不一致时，以后端为准纠正本地。
        // 场景：应用重启后后端标志重置、或某次同步失败 ——
        // 界面会一直显示和实际相反的状态，用户只能靠「重进一次设置」才发现。
        const localWants = Boolean(
          useSettings.getState().get("exclusiveOutput", false)
        );
        // busy 或刚拨过开关时不自愈：避免把用户的点击「弹回去」
        if (busyRef.current) return;
        if (Date.now() - lastToggleAt.current < 3000) return;

        // 🔴 自愈必须**有上限**，否则会变成无限循环把界面拖死。
        //
        // 血泪案例（2026-12-12）：用户「开独占 → 退出设置」后界面完全无响应。
        //   日志实证：`[ui] 同步独占开关=on · 生效=false` —— 设置写的是 true，
        //   后端 `exclusive_requested` 却是 false，两者永远对不上。
        //
        //   于是每 1.5s 的 refresh 都会：
        //     发现不一致 → settings.set(...) → 触发 SettingsDialog 重渲染
        //       → AudioOutputCard 重新挂载 → refresh() → 又发现不一致 → ...
        //   而 `settings.set` 还会 `api.setSetting` 写后端 → 持续 IPC 洪流
        //   → 主线程被占满 → 界面无响应（但窗口由 OS 管理，仍可拖边缩放）。
        //
        //   修法：每次挂载最多纠正 **3 次**。超过就说明后端根本接受不了这个值，
        //   再纠正下去只是空转。此时停下来并记一条日志，交给用户手动处理。
        // 🔴 轮询里**绝不写设置**。
        //
        // 这里原来做"自愈"：状态不一致就把设置改成后端的值。
        // 但设置一变 → App.tsx 的订阅就调 syncExclusiveFromSettings
        //   → nativeSetExclusive → 后台重建引擎（2-8s）
        //     → 重建期间轮询继续 → 又不一致 → 又写设置 → 又重建 ...
        // 这是一条能把主线程彻底占满的无限循环。
        //
        // 轮询是**只读**的。状态不一致只记一条日志便于排查，
        // 真正的对齐交给：① 后端幂等闸门 ② 用户下次手动切换。
        if (st.exclusive_requested !== localWants) {
          // 用一次性的 ref 防止同一秒刷几十条日志
          if (!mismatchLogged.current) {
            mismatchLogged.current = true;
            console.warn(
              `[exclusive] 状态不一致：设置=${localWants} 后端=${st.exclusive_requested}（仅提示，不自动改写）`
            );
          }
        } else {
          mismatchLogged.current = false;
        }
      })
      .catch(() => setStatus(null));
  }, []);

  useEffect(() => {
    refresh();
    void api.nativeDevices().then(setDevices).catch(() => setDevices([]));
    const t = window.setInterval(refresh, 1500);
    return () => window.clearInterval(t);
  }, [refresh]);

  /** 开了「跟随」时返回当前歌曲采样率，否则 undefined（让后端用固定 48k） */
  const srcRateIfMatching = async (matching: boolean) => {
    if (!matching) return undefined;
    const current = usePlayer.getState().playingSong;
    if (!current?.filepath) return undefined;
    return (await native.probeRate(current.filepath).catch(() => null)) ?? undefined;
  };

  const toggleExclusive = async () => {
    const next = !wantExclusive;
    lastToggleAt.current = Date.now();
    // 用户手动开启 → 清掉抖动风暴抑制，允许再试一次。
    // （抑制是会话级的，但用户可能换了设备/重启了驱动，情况已不同）
    if (next) native.clearExclusiveSuppression();
    setBusy(true);
    settings.set("exclusiveOutput", next);
    try {
      // 走 native 门面（内部更新 exclusiveEngaged / lastOptions，且后端命令等切换完成才返回真实状态），
      // 不再直调 api.nativeStart 绕过门面造成双路径状态分叉。
      const st = await native.setExclusive(next);
      setStatus(st);
    } catch (e) {
      // 🔴 必须留痕。原来这里是空 catch，失败时：
      //    开关悄悄弹回原位、没有任何提示 → 用户以为"点了没反应"，
      //    而我们连日志都没有，只能靠猜。
      settings.set("exclusiveOutput", !next);
      console.error("[exclusive] 切换失败，已回滚开关", e);
      toast.error(`切换独占失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const pickDevice = async (name: string) => {
    const prevDevice = device;
    settings.set("outputDevice", name);
    setBusy(true);
    try {
      const srcRate = await srcRateIfMatching(matchRate);
      // 经 native.start 走门面，保证 lastOptions 同步更新，看门狗重建不会回到旧设备
      const st = await native.start({
        device: name || null,
        matchSourceRate: matchRate,
        sourceRate: srcRate,
        exclusive: wantExclusive,
      });
      setStatus(st);
    } catch (e) {
      settings.set("outputDevice", prevDevice);
      console.error("[output] 切换输出设备失败，已回滚设置", e);
      toast.error(`切换输出设备失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const toggleMatchRate = async () => {
    const next = !matchRate;
    settings.set("matchSourceRate", next);
    setBusy(true);
    try {
      // 🔴 必须把**当前歌曲的采样率**一起传过去。
      // 之前这里传的是 undefined → 后端 pick_output_rate(None, true, 48000)
      // 只能回落到 48k → 采样率根本没变 → 用户打开「跟随」却仍显示
      // 「无重采样 未达成」。
      const srcRate = await srcRateIfMatching(next);
      const st = await native.start({
        device: device || null,
        matchSourceRate: next,
        sourceRate: srcRate,
        exclusive: wantExclusive,
      });
      setStatus(st);
    } catch (e) {
      settings.set("matchSourceRate", !next);
      console.error("[output] 跟随采样率切换失败，已回滚设置", e);
      toast.error(`切换跟随采样率失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const perfect = status?.bit_perfect ?? false;
  const engaged = status?.exclusive_engaged ?? false;

  return (
    <div className="space-y-3">
      {/* 比特完美指示（紧凑版）：播放卡片头已有 🟢/🔴 药丸，这里只补"为什么"
          和设备格式，避免同一件事在两处各占一大块 */}
      <div
        className={cn(
          "flex items-center gap-2 rounded-inner border px-3 py-2",
          perfect
            ? "border-[rgba(46,160,92,0.28)] bg-[rgba(46,160,92,0.08)]"
            : "border-white/60 bg-white/40"
        )}
      >
        <span
          className={cn(
            "flex h-4 w-4 shrink-0 items-center justify-center rounded-full",
            perfect ? "bg-[#2EA05C] text-white" : "bg-white/70 text-ink-3"
          )}
        >
          {perfect ? <Check size={10} strokeWidth={3} /> : <Ban size={9} strokeWidth={2.4} />}
        </span>
        <div className="flex min-w-0 flex-1 items-baseline gap-2">
          <p className="shrink-0 text-[11px] font-semibold text-ink">
            {perfect ? "完美比特" : "非比特完美"}
          </p>
          <p className="truncate text-[10px] leading-snug text-ink-3">
            {perfect
              ? // 只有真的旁路才说旁路；bit_perfect 为 true 时 EQ 与动态链必然都已旁路
                [
                  "独占",
                  "无重采样",
                  status?.eq_enabled ? "EQ 生效" : "EQ 旁路",
                  status?.dynamics_enabled ? "动态链生效" : "动态链旁路",
                  status?.exclusive_format || "",
                ]
                  .filter(Boolean)
                  .join(" · ")
              : status?.bit_perfect_reason ?? "引擎未启动"}
          </p>
        </div>
        {status?.running && (
          <span className="shrink-0 text-[9.5px] tabular-nums text-ink-3/80">
            {status.sample_rate} Hz · {status.channels} ch
          </span>
        )}
      </div>

      {/* 独占开关。
          🔴 这个开关表达的是「用户的设置」，不是「当前是否生效」。
          两者必须分开呈现 —— 之前只显示开关，用户看到亮着就以为独占在跑，
          而实际上引擎可能还没启动或已回退共享，于是和顶部「非比特完美」
          自相矛盾。现在开关旁边常驻一个生效状态徽标。 */}
      <Row
        icon={<HardDrive size={13} strokeWidth={2.2} />}
        title="WASAPI 独占模式"
        badge={
          !wantExclusive ? null : engaged ? (
            <span className="rounded-[5px] bg-[rgba(46,160,92,0.14)] px-1.5 py-0.5 text-[9px] font-bold text-[#0A6E55]">
              已生效
            </span>
          ) : (
            <span className="rounded-[5px] bg-[rgba(240,180,60,0.18)] px-1.5 py-0.5 text-[9px] font-bold text-[#8A5A00]">
              未生效
            </span>
          )
        }
        hint={
          !wantExclusive
            ? "关闭时经过系统混音器，会有一次重采样"
            : engaged
              ? "已绕过系统混音器，独占期间其它软件可能没声音（切到共享模式即可恢复）"
              : status?.exclusive_error
                ? "设备拒绝独占，已回退共享"
                : status?.running
                  ? "引擎尚未应用独占设置，切一首歌即可生效"
                  : "尚未开始播放（点播放后才会真正独占）"
        }
        warn={wantExclusive && !engaged && Boolean(status?.exclusive_error)}
      >
        <Switch on={wantExclusive} disabled={busy} onClick={toggleExclusive} />
      </Row>

      {/* 采样率跟随。独占下这一项已经隐含生效（独占按源采样率开流），
          置灰以免用户以为还需要单独打开。 */}
      <Row
        icon={<Speaker size={13} strokeWidth={2.2} />}
        title="跟随歌曲采样率"
        hint={
          // busy 时给出明确反馈：重建设备要 0.3-0.5 秒没声音，
          // 不说清楚用户会以为卡死了
          busy
            ? "正在重建输出设备…（约 0.5 秒无声音，播到当前位置会自动续上）"
            : matchRate
              ? "每首歌按自身采样率重开设备（切歌会静音 0.3-0.5 秒）"
              : `固定用设备默认采样率${status?.sample_rate ? `（当前 ${status.sample_rate} Hz）` : ""}，切歌无缝；与歌曲不一致时会重采样`
        }
      >
        <Switch on={matchRate} disabled={busy} onClick={toggleMatchRate} />
      </Row>

      {/* 设备选择。
          列表区**定高**：枚举是异步的（首次要 1~2 秒），不定高的话
          "未枚举到输出设备" → 一长串设备会让弹窗高度突然跳变。
          设备多了在框内滚动，弹窗高度不变。 */}
      <div className="rounded-inner border border-white/60 bg-white/40 p-3">
        <p className="text-[11.5px] font-semibold text-ink-2">输出设备</p>
        <div className="scroll-box mt-2 h-[92px] space-y-1 overflow-y-auto pr-1.5">
          <DeviceRow
            label="系统默认"
            active={!device}
            busy={busy}
            onClick={() => pickDevice("")}
          />
          {devices.map((d) => (
            <DeviceRow
              key={d.name}
              label={d.name}
              active={device === d.name}
              busy={busy}
              capable={d.exclusive_capable}
              onClick={() => pickDevice(d.name)}
            />
          ))}
          {devices.length === 0 && (
            <p className="px-2.5 py-1.5 text-[10.5px] text-ink-3">正在检测输出设备…</p>
          )}
        </div>
      </div>

      <BitPerfectGuide status={status} wantExclusive={wantExclusive} matchRate={matchRate} />

      {status?.exclusive_error && (
        <div className="flex items-start gap-2 rounded-inner border border-[rgba(240,67,92,0.22)] bg-[rgba(240,67,92,0.07)] p-2.5">
          <TriangleAlert size={12} className="mt-0.5 shrink-0 text-[#B71F35]" strokeWidth={2.4} />
          <p className="min-w-0 break-words text-[10.5px] leading-relaxed text-[#8E1A2C]">
            独占回退原因：{status.exclusive_error}
          </p>
        </div>
      )}
    </div>
  );
}

function Row({
  icon,
  title,
  hint,
  warn,
  badge,
  children,
}: {
  icon: React.ReactNode;
  title: string;
  hint: string;
  warn?: boolean;
  /** 标题旁的状态徽标（如「已生效」「未生效」） */
  badge?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div className="flex items-center gap-2.5 rounded-inner border border-white/60 bg-white/40 px-3 py-2.5">
      <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-white/70 text-ink-2">
        {icon}
      </span>
      <div className="min-w-0 flex-1">
        <p className="flex items-center gap-1.5 text-[11.5px] font-semibold text-ink">
          {title}
          {badge}
        </p>
        {/* 独占那条说明会比较长（要解释别的软件为什么没声音），
            这里允许两行并保持行距紧凑，不要 truncate */}
        <p className={cn("mt-0.5 text-[10.5px] leading-[1.45]", warn ? "text-[#B71F35]" : "text-ink-3")}>
          {hint}
        </p>
      </div>
      {children}
    </div>
  );
}

function DeviceRow({
  label,
  active,
  busy,
  capable,
  onClick,
}: {
  label: string;
  active: boolean;
  busy: boolean;
  /** undefined = 未知（"系统默认"这一项不探测） */
  capable?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      disabled={busy}
      onClick={onClick}
      className={cn(
        "flex w-full items-center gap-2 rounded-[10px] px-2.5 py-1.5 text-left transition-colors duration-150",
        active ? "bg-white text-ink shadow-[0_6px_16px_-12px_rgba(30,32,80,0.6)]" : "text-ink-2 hover:bg-white/60",
        busy && "opacity-60"
      )}
    >
      <span
        className={cn(
          "h-1.5 w-1.5 shrink-0 rounded-full",
          active ? "bg-accent" : "bg-ink-3/30"
        )}
      />
      <span className="min-w-0 truncate text-[11px] font-medium">{label}</span>
      {capable === false && (
        <span
          className="ml-auto shrink-0 rounded-[5px] bg-[rgba(120,126,180,0.14)] px-1.5 py-0.5 text-[9px] font-semibold text-ink-3"
          title="该设备不支持 WASAPI 独占，只能走共享模式"
        >
          无独占
        </span>
      )}
    </button>
  );
}

function Switch({ on, disabled, onClick }: { on: boolean; disabled?: boolean; onClick: () => void }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      disabled={disabled}
      onClick={onClick}
      className={cn(
        "relative h-[22px] w-[38px] shrink-0 rounded-full transition-colors duration-200",
        on ? "bg-accent" : "bg-[rgba(120,126,180,0.3)]",
        disabled && "opacity-50"
      )}
    >
      <span
        className={cn(
          "absolute top-[3px] h-4 w-4 rounded-full bg-white shadow-sm transition-all duration-200",
          on ? "left-[19px]" : "left-[3px]"
        )}
      />
    </button>
  );
}

/**
 * 「怎么设置才比特完美」的详细说明。
 *
 * 设计意图：用户看到「非比特完美」时最想知道的是**下一步该点哪里**，
 * 而不是一段原理。所以这里做成实时清单 —— 四项条件各自标出
 * 达成/未达成，未达成的那几条同时给出操作指引。
 *
 * 四项条件（与 `native_playback.rs` 的判定一一对应，改那边要同步改这里）：
 * 1. 独占已生效
 * 2. 无重采样（源采样率 == 输出采样率）
 * 3. EQ 旁路
 * 4. 动态链全关
 */
function BitPerfectGuide({
  status,
  wantExclusive,
  matchRate,
}: {
  status: NativeStatus | null;
  wantExclusive: boolean;
  /** 「跟随歌曲采样率」开关状态 —— 文案要区分"开了跟随"和"没开但恰好一致" */
  matchRate: boolean;
}) {
  const [open, setOpen] = useState(false);

  const engaged = status?.exclusive_engaged ?? false;
  // 直接用后端给的 rate_matched。
  // 🔴 之前是靠 `bit_perfect_reason` 是否以「已重采样」开头来推断，
  // 一旦 reason 是「EQ 已启用」或「动态链已启用」，就推不出采样率到底一不一致，
  // 结果「跟随采样率」关着也显示「无重采样 已达成」—— 用户当场发现了。
  const rateOk = Boolean(status?.running && status.rate_matched);
  const eqOk = status ? !status.eq_enabled : false;
  const dynOk = status ? !status.dynamics_enabled : false;
  const allOk = engaged && rateOk && eqOk && dynOk;

  const items: Array<{
    ok: boolean;
    title: string;
    how: string;
    fail: string;
  }> = [
    {
      ok: engaged,
      title: "WASAPI 独占",
      how: "打开上面「WASAPI 独占模式」开关。独占会绕过 Windows 混音器，是唯一能比特完美的路径。",
      fail: !wantExclusive
        ? "开关现在是关的，打开它。"
        : status?.exclusive_error
          ? `设备拒绝了独占：${status.exclusive_error}`
          : "点播放后才会尝试独占，先播一首歌看看。",
    },
    {
      ok: rateOk,
      title: "无重采样",
      // 达成有两种完全不同的原因，文案必须分开写：
      // a) 开了跟随 → 我们是按歌曲采样率开的设备
      // b) 没开跟随，但歌曲采样率恰好等于设备默认（如都是 48k）
      //    → 这一次侥幸命中，换一首不同采样率的歌就会不成立
      // 只写"打开跟随"会让 (b) 的用户困惑：我明明没开，怎么就说要开？
      how: rateOk
        ? matchRate
          ? "已开启「跟随歌曲采样率」，设备按当前歌曲自己的采样率开流，没有做转换。"
          : `没有开启跟随，但当前歌曲采样率（${status?.source_rate ?? 0} Hz）恰好与输出设备默认采样率（${status?.sample_rate ?? 0} Hz）相同，所以同样没有重采样。换一首不同采样率的歌就会重采样 —— 想一直保持打开「跟随歌曲采样率」。`
        : "打开「跟随歌曲采样率」。这样每首歌按它自己的采样率（44.1k / 48k / 96k…）重新打开设备，不做任何转换。代价是切歌会静音 0.3–0.5 秒。",
      fail: status?.source_rate
        ? `源 ${status.source_rate} Hz → 输出 ${status.sample_rate} Hz，音频被重采样了。打开「跟随歌曲采样率」。`
        : "还不知道源采样率（先播一首歌）。若「跟随歌曲采样率」是关的，44.1k 的歌会被重采样成设备默认采样率。",
    },
    {
      ok: eqOk,
      title: "EQ 旁路",
      how: "把均衡器关掉（播放栏右侧的 EQ 按钮，或快捷键）。EQ 只要有一档增益不为 0，数据就已经被改过。",
      fail: "均衡器正在生效。关掉 EQ 再听。",
    },
    {
      ok: dynOk,
      title: "动态链全关",
      how: "打开效果面板，把「动态低频 / 谐波激励 / 压缩 / 立体声加宽 / 混响 / 次声滤波」全部归零或关闭。立体声加宽要停在 100（100 = 原样）。",
      fail: "动态处理链有一档在动（压缩、混响、加宽等），数据被处理过了。",
    },
  ];

  return (
    <div className="rounded-inner border border-white/60 bg-white/40 p-3">
      <button
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-2 text-left"
      >
        <span
          className={cn(
            "flex h-4 w-4 shrink-0 items-center justify-center rounded-full",
            allOk ? "bg-[#2EA05C] text-white" : "bg-white/70 text-ink-3"
          )}
        >
          {allOk ? <Check size={10} strokeWidth={3} /> : <span className="h-[3px] w-[3px] rounded-full bg-ink-3" />}
        </span>
        <span className="min-w-0 flex-1 text-[11.5px] font-semibold text-ink-2">
          怎么设置才完美比特
          <span className="ml-1.5 font-medium text-ink-3">
            {allOk ? "四项都满足" : `${items.filter((i) => i.ok).length}/4 已满足`}
          </span>
        </span>
        <ChevronDown
          size={12}
          className={cn(
            "shrink-0 text-ink-3 transition-transform duration-200",
            open && "rotate-180"
          )}
        />
      </button>

      <AnimatePresence initial={false}>
        {open && (
          <motion.div
            initial={{ height: 0, opacity: 0 }}
            animate={{ height: "auto", opacity: 1 }}
            exit={{ height: 0, opacity: 0 }}
            transition={{ duration: 0.2, ease: [0.22, 1, 0.36, 1] }}
            className="overflow-hidden"
          >
            <ol className="mt-2.5 space-y-2">
              {items.map((it, i) => (
                <li key={it.title} className="flex gap-2">
                  <span
                    className={cn(
                      "mt-[1px] flex h-[15px] w-[15px] shrink-0 items-center justify-center rounded-full text-[9px] font-bold",
                      it.ok
                        ? "bg-[rgba(46,160,92,0.16)] text-[#0A6E55]"
                        : "bg-[rgba(240,67,92,0.12)] text-[#B71F35]"
                    )}
                  >
                    {it.ok ? <Check size={9} strokeWidth={3.2} /> : i + 1}
                  </span>
                  <div className="min-w-0 flex-1">
                    <p className="flex items-center gap-1.5 text-[10.5px] font-semibold text-ink">
                      {it.title}
                      <span
                        className={cn(
                          "rounded-[4px] px-1 py-[0.5px] text-[8.5px] font-bold",
                          it.ok
                            ? "bg-[rgba(46,160,92,0.14)] text-[#0A6E55]"
                            : "bg-[rgba(240,67,92,0.12)] text-[#B71F35]"
                        )}
                      >
                        {it.ok ? "已达成" : "未达成"}
                      </span>
                    </p>
                  </div>
                </li>
              ))}
            </ol>
            {/* 精简版比特完美说明：默认折叠在展开区里，不占常驻版面 */}
            <div className="mt-2.5 space-y-1 border-t border-white/50 pt-2 text-[10px] leading-relaxed text-ink-3">
              <p>
                <b className="text-ink-2">四项全绿才叫比特完美</b>：PCM 原样送进声卡，
                不经混音器、不重采样、不做 DSP。
              </p>
              <p>
                ⓘ 软件音量不计入判定（独占下是声卡侧衰减）；部分板载声卡驱动会对
                44.1k 自行转换，那是硬件层面，软件无法绕过。
              </p>
            </div>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}
