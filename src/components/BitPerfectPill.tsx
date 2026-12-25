import { useEffect, useState } from "react";
import { api, type NativeStatus } from "@/lib/api";

/**
 * 比特完美状态药丸：🟢 完美比特 / 🔴 已重采样。
 *
 * 只读指示，放在播放卡片顶部的状态行里 —— 用户一眼能看到当前输出是否
 * 原样送到设备，不必每次进设置页查。设置页里的详细卡片仍保留（含原因与格式）。
 *
 * 每 2 秒轮询一次；窗口隐藏时不动（没有意义，还会白跑 IPC）。
 */
export function BitPerfectPill() {
  const [status, setStatus] = useState<NativeStatus | null>(null);

  useEffect(() => {
    let alive = true;
    const tick = () => {
      if (document.visibilityState !== "visible") return;
      void api
        .nativeStatus()
        .then((s) => alive && setStatus(s))
        .catch(() => alive && setStatus(null));
    };
    tick();
    const t = window.setInterval(tick, 2000);
    return () => {
      alive = false;
      window.clearInterval(t);
    };
  }, []);

  // 引擎没跑就别占位置（避免"未启动"这种没信息量的红点常驻）
  if (!status?.running) return null;

  const perfect = status.bit_perfect;
  const reason = status.bit_perfect_reason ?? "";
  const label = perfect
    ? "完美比特"
    : !status.exclusive_engaged
      ? "共享输出"
      : status.sample_rate !== status.source_rate && status.source_rate > 0
        ? "已重采样"
        : reason.includes("EQ")
          ? "EQ 生效中"
          : reason.includes("动态")
            ? "音效处理中"
            : "非比特完美";
  const detail = perfect
    ? `${status.device || "默认设备"} · ${status.sample_rate} Hz · ${status.channels} ch · ${
        status.exclusive_format || "独占"
      } · ${status.eq_enabled ? "EQ 生效" : "EQ 旁路"}`
    : `${reason}${status.device ? ` · ${status.device}` : ""} · ${status.sample_rate} Hz`;

  // 和旁边的「54 行歌词」「标准」用同一套 pill 外观：
  // 白底玻璃 + 描边 + 正文色字，**不加**自定义底色/底色文字色。
  // 唯一区分就是状态点本身（绿 / 红），与左边「正在播放」那颗呼吸圆点同一语义。
  return (
    <span className="pill" title={detail}>
      <span
        className="h-1.5 w-1.5 rounded-full"
        style={{
          background: perfect ? "#2EA05C" : "#F0435C",
          boxShadow: perfect
            ? "0 0 8px rgba(46,160,92,0.6)"
            : "0 0 8px rgba(240,67,92,0.55)",
        }}
      />
      {label}
    </span>
  );
}
