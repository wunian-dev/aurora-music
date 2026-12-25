import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "./ui/Button";

/**
 * 封面裁切器 —— 用户选了本地图片后，在这块画布上拖动/缩放裁切框，
 * 确认后把裁切后的正方形 JPEG（base64，不带 data URL 前缀）回传。
 *
 * 交互：
 *  - 画布显示整张图（按容器等比适配）；
 *  - 橙色方框 = 裁切区域，内部拖动整体移动，拖四角/边「把手」改大小；
 *  - 输出固定正方形（头像/封面），裁完用 canvas 重新绘制到 512×512 输出 JPEG。
 *
 * 不使用任何第三方库：pointer 事件 + canvas 足够，体积为零。
 */
interface Props {
  /** 原图 data URL（或可访问的 URL） */
  src: string;
  /** 确认：返回裁好的 base64（裸 base64，不含 data: 前缀） */
  onConfirm(base64: string): void;
  onCancel(): void;
}

type Pt = { x: number; y: number };

export function CoverCropper({ src, onConfirm, onCancel }: Props) {
  const wrapRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [img, setImg] = useState<HTMLImageElement | null>(null);
  const [err, setErr] = useState("");
  /** 裁切框在「显示坐标」中的位置（相对图片左上角） */
  const [crop, setCrop] = useState({ x: 0, y: 0, w: 0, h: 0 });
  /** 图片在容器里的显示尺寸（保持宽高比适配后） */
  const [disp, setDisp] = useState({ w: 0, h: 0 });

  // 加载图片
  useEffect(() => {
    setErr("");
    setImg(null);
    const i = new Image();
    i.crossOrigin = "anonymous";
    i.onload = () => setImg(i);
    i.onerror = () => setErr("图片加载失败");
    i.src = src;
    return () => {
      i.onload = null;
      i.onerror = null;
    };
  }, [src]);

  // 适配容器：计算显示尺寸，并把裁切框初始化为居中的正方形（边长为短边）
  useEffect(() => {
    if (!img || !wrapRef.current) return;
    const box = wrapRef.current.getBoundingClientRect();
    const maxW = box.width - 24;
    const maxH = box.height - 24;
    if (maxW <= 0 || maxH <= 0) return;
    const ratio = Math.min(maxW / img.naturalWidth, maxH / img.naturalHeight, 1);
    const w = Math.round(img.naturalWidth * ratio);
    const h = Math.round(img.naturalHeight * ratio);
    setDisp({ w, h });
    const side = Math.min(w, h);
    setCrop({ x: (w - side) / 2, y: (h - side) / 2, w: side, h: side });
  }, [img]);

  // 画布绘制：显示整图 + 裁切框外的暗化 + 裁切框边框 + 把手
  const redraw = useCallback(() => {
    const canvas = canvasRef.current;
    if (!canvas || !img || disp.w <= 0) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.round(disp.w * dpr);
    canvas.height = Math.round(disp.h * dpr);
    canvas.style.width = `${disp.w}px`;
    canvas.style.height = `${disp.h}px`;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, disp.w, disp.h);
    ctx.drawImage(img, 0, 0, disp.w, disp.h);

    // 裁切框外暗化
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, 0, disp.w, disp.h);
    ctx.rect(crop.x, crop.y, crop.w, crop.h);
    ctx.fillStyle = "rgba(10,10,20,0.55)";
    ctx.fill("evenodd");
    ctx.restore();

    // 裁切框
    ctx.strokeStyle = "#fff";
    ctx.lineWidth = 1.5;
    ctx.strokeRect(crop.x + 0.5, crop.y + 0.5, crop.w - 1, crop.h - 1);

    // 四角把手
    const s = 10;
    const corners: Pt[] = [
      { x: crop.x, y: crop.y },
      { x: crop.x + crop.w, y: crop.y },
      { x: crop.x, y: crop.y + crop.h },
      { x: crop.x + crop.w, y: crop.y + crop.h },
    ];
    ctx.fillStyle = "#fff";
    for (const c of corners) {
      ctx.fillRect(c.x - s / 2, c.y - s / 2, s, s);
    }
    // 九宫格辅助线
    ctx.strokeStyle = "rgba(255,255,255,0.45)";
    ctx.lineWidth = 0.6;
    for (let k = 1; k <= 2; k++) {
      ctx.beginPath();
      ctx.moveTo(crop.x + (crop.w * k) / 3, crop.y);
      ctx.lineTo(crop.x + (crop.w * k) / 3, crop.y + crop.h);
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(crop.x, crop.y + (crop.h * k) / 3);
      ctx.lineTo(crop.x + crop.w, crop.y + (crop.h * k) / 3);
      ctx.stroke();
    }
  }, [img, disp, crop]);

  useEffect(() => {
    redraw();
  }, [redraw]);

  /** 指针操作状态：drag = 整体移动；resize = 某角拖动；保持正方形 */
  const dragRef = useRef<
    | { kind: "move"; sx: number; sy: number; ox: number; oy: number }
    | { kind: "resize"; sx: number; sy: number; corner: string; ox: number; oy: number; ow: number; oh: number }
    | null
  >(null);

  const onPointerDown = (e: React.PointerEvent<HTMLCanvasElement>) => {
    if (!img) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const y = e.clientY - rect.top;
    const hit = 12;
    const near = (px: number, py: number) =>
      Math.abs(x - px) <= hit && Math.abs(y - py) <= hit;
    const right = crop.x + crop.w;
    const bottom = crop.y + crop.h;
    let corner = "";
    if (near(crop.x, crop.y)) corner = "tl";
    else if (near(right, crop.y)) corner = "tr";
    else if (near(crop.x, bottom)) corner = "bl";
    else if (near(right, bottom)) corner = "br";
    if (corner) {
      dragRef.current = {
        kind: "resize",
        sx: x,
        sy: y,
        corner,
        ox: crop.x,
        oy: crop.y,
        ow: crop.w,
        oh: crop.h,
      };
      e.currentTarget.setPointerCapture(e.pointerId);
      return;
    }
    // 框内 → 移动
    if (x >= crop.x && x <= right && y >= crop.y && y <= bottom) {
      dragRef.current = { kind: "move", sx: x, sy: y, ox: crop.x, oy: crop.y };
      e.currentTarget.setPointerCapture(e.pointerId);
    }
  };

  const onPointerMove = (e: React.PointerEvent<HTMLCanvasElement>) => {
    const d = dragRef.current;
    if (!d) return;
    const rect = e.currentTarget.getBoundingClientRect();
    const x = e.clientX - rect.left;
    const y = e.clientY - rect.top;
    const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));
    if (d.kind === "move") {
      const nx = clamp(d.ox + (x - d.sx), 0, disp.w - crop.w);
      const ny = clamp(d.oy + (y - d.sy), 0, disp.h - crop.h);
      setCrop((c) => ({ ...c, x: nx, y: ny }));
    } else {
      // 四角缩放（保持正方形）：固定对角点，改边长
      const dx = x - d.sx;
      const dy = y - d.sy;
      // 向外拉为正、向内收为负 —— 按角点方向取符号
      const grow =
        d.corner === "br"
          ? Math.max(dx, dy)
          : d.corner === "tl"
            ? Math.max(-dx, -dy)
            : d.corner === "tr"
              ? Math.max(dx, -dy)
              : Math.max(-dx, dy);
      // 固定对角锚点 (ax, ay)，按锚点到画布边界的最大可容纳边长夹 side：
      // 不先 clamp x/y 再夹回坐标（那会让对角锚点漂移）
      let ax = d.ox, ay = d.oy, maxSide = Math.min(disp.w - ax, disp.h - ay);
      if (d.corner === "tl") {
        ax = d.ox + d.ow; ay = d.oy + d.oh;
        maxSide = Math.min(ax, ay);
      } else if (d.corner === "tr") {
        ax = d.ox; ay = d.oy + d.oh;
        maxSide = Math.min(disp.w - ax, ay);
      } else if (d.corner === "bl") {
        ax = d.ox + d.ow; ay = d.oy;
        maxSide = Math.min(ax, disp.h - ay);
      }
      const side = Math.max(20, Math.min(d.ow + grow, maxSide));
      const nx = d.corner === "tl" || d.corner === "bl" ? ax - side : ax;
      const ny = d.corner === "tl" || d.corner === "tr" ? ay - side : ay;
      setCrop({ x: nx, y: ny, w: side, h: side });
    }
  };

  const onPointerUp = (e: React.PointerEvent<HTMLCanvasElement>) => {
    dragRef.current = null;
    try {
      e.currentTarget.releasePointerCapture(e.pointerId);
    } catch {
      /* ignore */
    }
  };

  /** 确认：把裁切区域画到 512×512 输出 */
  const confirm = () => {
    if (!img) return;
    const scale = img.naturalWidth / disp.w; // 显示坐标 → 原图坐标
    const out = 512;
    const c = document.createElement("canvas");
    c.width = out;
    c.height = out;
    const ctx = c.getContext("2d");
    if (!ctx) return;
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(
      img,
      crop.x * scale,
      crop.y * scale,
      crop.w * scale,
      crop.h * scale,
      0,
      0,
      out,
      out
    );
    const dataUrl = c.toDataURL("image/jpeg", 0.9);
    const b64 = dataUrl.split(",")[1] ?? "";
    onConfirm(b64);
  };

  return (
    <div className="flex h-full min-h-0 flex-col gap-3">
      {err ? (
        <div className="flex flex-1 items-center justify-center text-[12px] text-[#B71F35]">
          {err}
        </div>
      ) : (
        <div
          ref={wrapRef}
          className="flex min-h-0 flex-1 items-center justify-center overflow-hidden rounded-inner border border-white/60 bg-[rgba(20,22,40,0.06)]"
          style={{ minHeight: 280 }}
        >
          <canvas
            ref={canvasRef}
            onPointerDown={onPointerDown}
            onPointerMove={onPointerMove}
            onPointerUp={onPointerUp}
            onPointerCancel={onPointerUp}
            className="block cursor-crosshair touch-none select-none"
          />
        </div>
      )}
      <div className="flex shrink-0 items-center justify-between gap-2">
        <p className="text-[10.5px] text-ink-3">
          拖动方框移动位置，拖四角缩放；输出为 512×512 方形封面。
        </p>
        <div className="flex items-center gap-2">
          <Button variant="ghost" size="sm" onClick={onCancel}>
            取消
          </Button>
          <Button variant="accent" size="sm" disabled={!img} onClick={confirm}>
            使用这张封面
          </Button>
        </div>
      </div>
    </div>
  );
}
