import {
  CheckCheck,
  Disc3,
  Download,
  FileMusic,
  FileWarning,
  Files,
  ListMusic,
  Loader2,
  PenLine,
  RefreshCw,
  Sparkles,
  Stethoscope,
  Tags,
  Trash2,
  Type,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "@/lib/api";
import type { EnrichWant, HealthDimension, HealthDimKey, HealthIssue, HealthOverview, LazyEnqueueRequest, Song } from "@/lib/types";
import { findInFlightDownload } from "@/lib/onlineActions";
import { useApp } from "@/store/app";
import { usePlayer } from "@/store/player";
import { toast } from "@/store/toast";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { RenamePanel } from "./RenamePanel";
import { cn } from "@/lib/utils";

const DIM_ICON: Record<HealthDimKey, React.ReactNode> = {
  missing: <FileWarning size={14} />,
  duplicate: <Files size={14} />,
  tags: <Tags size={14} />,
  quality: <Disc3 size={14} />,
  lyric: <Type size={14} />,
  cover: <FileMusic size={14} />,
  naming: <Stethoscope size={14} />,
  metaname: <PenLine size={14} />,
  all: <ListMusic size={14} />,
};

interface Props {
  open: boolean;
  onClose(): void;
  /** 从体检页「一键补全」跳到抓取器；want 依维度自动带（media → 歌词+封面，tags → 标签） */
  onEnrich(ids: string[], want?: EnrichWant): void;
  /** 手动补全：编辑选中（或整个维度）歌曲的信息（队列式逐首） */
  onManualEdit(songs: Song[]): void;
  /** 触发按钮，弹窗以它为锚点「长出来 / 缩回去」 */
  anchor?: HTMLElement | null;
}

/**
 * 曲库体检。
 *
 * 只读扫描，点哪个维度才算哪个（`health_detail`）。
 * 左侧是维度与计数，中间是问题明细，底部是批量操作。
 */
export function HealthDialog({ open, onClose, onEnrich, onManualEdit, anchor }: Props) {
  const [overview, setOverview] = useState<HealthOverview | null>(null);
  const [loadingOverview, setLoadingOverview] = useState(false);
  const [active, setActive] = useState<HealthDimKey | null>(null);
  const [detail, setDetail] = useState<HealthDimension | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  /** 正在编辑改名的曲目 id 列表（null = 没在改名） */
  const [renaming, setRenaming] = useState<string[] | null>(null);
  /** 「重下高音质」进行中（防止重复点击） */
  const [redownloading, setRedownloading] = useState(false);
  /** 「歌名与文件名不同」一键对齐进行中 */
  const [aligning, setAligning] = useState(false);
  const overviewSeq = useRef(0);
  const detailSeq = useRef(0);

  const runOverview = useCallback(async () => {
    const seq = ++overviewSeq.current;
    const dSeq = ++detailSeq.current;
    setLoadingOverview(true);
    try {
      const res = await api.healthScan();
      if (seq !== overviewSeq.current) return;
      setOverview(res);
      // 同步红点状态：问题数 > 已忽略数量才亮（体检里看到的与红点口径一致）
      useApp.getState().syncHealthIssues(res.dims);
      // 默认打开第一个已有明细的维度（重复曲目后端会直接带回明细），
      // 否则打开第一个有问题的维度并现算
      const withItems = res.dims.find((d) => d.items.length > 0);
      if (withItems) {
        setActive(withItems.key);
        setDetail(withItems);
        setSelected(new Set());
      } else {
        const firstBad = res.dims.find((d) => d.count > 0);
        if (firstBad) {
          setActive(firstBad.key);
          setSelected(new Set());
          setLoadingDetail(true);
          void api
            .healthDetail(firstBad.key)
            .then((d) => { if (dSeq === detailSeq.current) setDetail(d); })
            .catch((e) => { if (dSeq === detailSeq.current) toast.error(`读取明细失败：${e}`); })
            .finally(() => { if (dSeq === detailSeq.current) setLoadingDetail(false); });
        } else {
          setActive(null);
          setDetail(null);
        }
      }
    } catch (e) {
      if (seq === overviewSeq.current) toast.error(`体检失败：${e}`);
    } finally {
      if (seq === overviewSeq.current) setLoadingOverview(false);
    }
  }, []);

  const loadDetail = async (key: HealthDimKey) => {
    const seq = ++detailSeq.current;
    setActive(key);
    setSelected(new Set());
    setLoadingDetail(true);
    try {
      const res = await api.healthDetail(key);
      if (seq !== detailSeq.current) return;
      setDetail(res);
    } catch (e) {
      if (seq !== detailSeq.current) return;
      toast.error(`读取明细失败：${e}`);
      setDetail(null);
    } finally {
      if (seq === detailSeq.current) setLoadingDetail(false);
    }
  };

  /** 刷新当前停留的维度与左栏计数（不跳维度），并同步主曲库快照（体检内批量改名后必做） */
  const refreshCurrentDim = useCallback(async () => {
    try {
      const snap = await api.snapshot();
      useApp.getState().applySnapshot(snap);
    } catch { /* 主库同步失败不阻塞体检刷新 */ }
    try {
      const ov = await api.healthScan();
      setOverview(ov);
      useApp.getState().syncHealthIssues(ov.dims);
    } catch { /* 忽略 */ }
    const curActive = active;
    if (curActive) {
      const seq = ++detailSeq.current;
      try {
        const d = await api.healthDetail(curActive);
        if (seq === detailSeq.current) {
          setDetail(d);
          setSelected(new Set());
        }
      } catch { /* 保持旧明细 */ }
    }
  }, [active]);

  useEffect(() => {
    if (!open) return;
    setOverview(null);
    setActive(null);
    setDetail(null);
    setSelected(new Set());
    setRenaming(null);
    void runOverview();
  }, [open, runOverview]);

  const toggle = (id: string) =>
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  const allPicked = detail ? detail.items.length > 0 && selected.size === detail.items.length : false;
  const toggleAll = () => {
    if (!detail) return;
    setSelected(allPicked ? new Set() : new Set(detail.items.map((i) => i.id)));
  };

  const doEnrich = () => {
    const ids = selected.size > 0 ? [...selected] : (detail?.items.map((i) => i.id) ?? []);
    if (ids.length === 0) {
      toast.info("没有要补的曲目");
      return;
    }
    // 按维度带上默认 want：无歌词 → 只补歌词；无封面 → 只补封面；标签残缺 → 补标签（+封面）
    const want: EnrichWant =
      active === "lyric"
        ? { lyric: true, cover: false, tag: false }
        : active === "cover"
          ? { lyric: false, cover: true, tag: false }
          : { lyric: false, cover: true, tag: true };
    onEnrich(ids, want);
  };

  /** 手动补全：把选中（或当前维度全部）的歌带进歌曲信息编辑器，逐首手动改 */
  const doManualEdit = () => {
    const ids = selected.size > 0 ? [...selected] : (detail?.items.map((i) => i.id) ?? []);
    if (ids.length === 0) {
      toast.info("没有要编辑的曲目");
      return;
    }
    const all = useApp.getState().songs;
    const songs = ids
      .map((id) => all.find((s) => s.id === id))
      .filter((s): s is Song => Boolean(s));
    if (songs.length === 0) {
      toast.info("找不到这些曲目");
      return;
    }
    onManualEdit(songs);
  };

  /**
   * 导出当前维度的问题清单为 CSV。
   *
   * 用 `save()` 让用户选位置（而不是直接写到某处）——
   * 导出是低频操作，用户通常要指定到一个方便找到的地方。
   * BOM 头必须有：Excel 打开无 BOM 的 UTF-8 CSV 会把中文显示成乱码。
   */
  const exportCsv = async () => {
    if (!detail || detail.items.length === 0) {
      toast.info("当前分类没有可导出的条目");
      return;
    }
    const esc = (v: string) => `"${(v ?? "").replace(/"/g, '""')}"`;
    const header = ["歌曲名", "歌手", "问题", "文件路径"].map(esc).join(",");
    const rows = detail.items.map((it) =>
      [it.title, it.artist, it.detail, it.path].map(esc).join(",")
    );
    // 「全部歌曲」维度：导出完整详细信息（格式/码率/采样率/位深/声道/时长/大小/专辑/流派/年份/封面/歌词/无损）
    const isAll = detail.key === "all";
    const allHeader = [
      "歌曲名", "歌手", "专辑", "专辑艺术家", "格式", "码率(kbps)", "采样率(Hz)",
      "位深(bit)", "声道", "时长", "文件大小(字节)", "年份", "音轨号", "流派",
      "有封面", "有歌词", "无损", "在线", "文件路径",
    ].map(esc).join(",");
    const allRows = detail.items.map((it) => {
      const m = it.meta;
      return [
        it.title,
        it.artist,
        m?.album ?? "",
        m?.albumArtist ?? "",
        m?.format ?? "",
        String(m?.bitrate ?? 0),
        String(m?.sampleRate ?? 0),
        String(m?.bitsPerSample ?? 0),
        String(m?.channels ?? 0),
        String(it.duration),
        String(it.size),
        m?.year != null ? String(m.year) : "",
        m?.trackNo != null ? String(m.trackNo) : "",
        m?.genre ?? "",
        m?.hasCover ? "是" : "否",
        m?.hasLyric ? "是" : "否",
        m?.lossless ? "是" : "否",
        it.online ? "是" : "否",
        it.path,
      ].map(esc).join(",");
    });
    const csv = "\uFEFF" + [isAll ? allHeader : header, ...(isAll ? allRows : rows)].join("\r\n");

    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({
        defaultPath: `曲库体检-${detail.label}.csv`,
        filters: [{ name: "CSV", extensions: ["csv"] }],
      });
      if (!path) return;
      await api.writeTextFile(path, csv);
      toast.info(`已导出 ${detail.items.length} 条到 ${path.split(/[\\/]/).pop()}`);
    } catch (e) {
      toast.error(`导出失败：${e}`);
    }
  };

  const doRemove = async () => {
    const ids = selected.size > 0 ? [...selected] : [];
    if (ids.length === 0) {
      toast.info("先勾选要移出的曲目");
      return;
    }
    try {
      // 先记住当前播放曲目 id（不受 applySnapshot 后 index 重定位影响），删除后对被移除的在播曲执行 stop
      const before = usePlayer.getState();
      const curIdBefore = before.playingId || before.current()?.id || "";
      const snap = await api.removeSongs(ids);
      useApp.getState().applySnapshot(snap);
      if (curIdBefore && ids.includes(curIdBefore)) usePlayer.getState().stop();
      toast.info(`已从音乐库移除 ${ids.length} 首（本地文件未动；在线歌缓存已一并清理）`);
      void runOverview();
    } catch (e) {
      toast.error(`移除失败：${e}`);
    }
  };

  /**
   * 重下高音质：对选中的（或整个 quality 维度）曲目逐首发起下载。
   *
   * 在线歌：直接用其 online.sourceId/trackId 走 resolveTrack → downloadEnqueue。
   * 本地低码率歌：先联网搜一遍（歌名 + 歌手），取第一条能下载的结果，再 resolveTrack。
   * 下载完成后入库时会自动替换旧的低码率本地条目（移回收站），见后端 replace_low_bitrate_local。
   */
  const doRedownload = async () => {
    const ids = selected.size > 0 ? [...selected] : (detail?.items.map((i) => i.id) ?? []);
    if (ids.length === 0) {
      toast.info("没有要重下的曲目");
      return;
    }
    const all = useApp.getState().songs;
    const songs = ids
      .map((id) => all.find((s) => s.id === id))
      .filter((s): s is (typeof all)[number] => Boolean(s));
    let failed = 0;
    let skipped = 0;
    let firstErr = "";
    setRedownloading(true);
    try {
      const reqs: LazyEnqueueRequest[] = [];
      for (const song of songs) {
        try {
          let sourceId = song.online?.sourceId ?? "";
          let trackId = song.online?.trackId ?? "";
          if (sourceId && trackId) {
            // 已在途的歌不重复入队，避免误把普通在途任务标成「替换低码率」
            if (await findInFlightDownload(sourceId, trackId)) {
              skipped += 1;
              continue;
            }
          }
          if (!sourceId || !trackId) {
            // 本地低码率歌：搜索定位来源曲目身份（取直链交给后端 Worker 并发解析，不再在此串行等 resolveTrack）
            const query = song.artist ? `${song.title} ${song.artist}` : song.title;
            const res = await api.musicSearch(query);
            const hit = res.results.find((r) => r.effectiveQuality !== null) ?? res.results[0];
            if (!hit) throw new Error("没有找到可下载的来源");
            sourceId = hit.sourceId;
            trackId = hit.trackId;
          }
          // 不传 preferred → 后端 Worker 取下载设置里的当前音质（downloadQuality）
          // replaceLowerQuality 直接持久化在后端任务对象上（跨重载/重启标记不丢，完成后入库自动替换旧低码率文件）
          reqs.push({
            sourceId,
            trackId,
            title: song.title,
            artist: song.artist,
            album: song.album,
            durationSecs: song.duration > 0 ? Math.round(song.duration / 1000) : undefined,
            replaceLowerQuality: true,
          });
        } catch (e) {
          failed += 1;
          if (!firstErr) firstErr = `${song.title}：${String((e as Error)?.message || e).slice(0, 90)}`;
          void api.nativeLog(`[重下高音质] ${song.title} 失败: ${String(e)}`).catch(() => {});
        }
      }
      // 一次 IPC 批量入队，后端只广播一次队列变更
      if (reqs.length > 0) {
        await api.downloadEnqueueBatch(reqs);
      }
      if (reqs.length > 0) {
        toast.success(
          `已加入下载队列 ${reqs.length} 首（后台自动取链下载，完成后自动替换旧低码率文件）` +
            (skipped > 0 ? `；另有 ${skipped} 首已在队列中已跳过` : "")
        );
      } else if (skipped > 0 && failed === 0) {
        toast.info(`${skipped} 首均已在下载队列中，无需重复添加`);
      }
      if (failed > 0) toast.error(`${failed} 首没能加入队列${firstErr ? `（${firstErr}）` : ""}`);
    } finally {
      setRedownloading(false);
    }
  };

  /** 进入改名面板：有勾选就用勾选的，没勾选就用当前维度全部 */
  const doRename = () => {
    const ids = selected.size > 0 ? [...selected] : (detail?.items.map((i) => i.id) ?? []);
    if (ids.length === 0) {
      toast.info("没有要改名的曲目");
      return;
    }
    setRenaming(ids);
  };

  /**
   * 是否处于"正在编辑"状态。
   *
   * 🔴 改名面板是一个**独占的编辑会话**：它持有用户勾选的 id 列表和预演结果。
   *    如果此刻还能切维度 / 重新检查 / 关窗口，就会产生两种坏状态：
   *      ① 面板还开着，但 `detail` 变成了另一个维度 → 面板数据和底部按钮对不上
   *      ② 关窗口后改名面板的状态残留，下次打开看到上一次的预演结果
   *    所以编辑期间把**所有会改变上下文或离场的入口**全部禁用。
   *
   *    注意：不改 `pointer-events: none`，而是逐个 `disabled` ——
   *    前者会让整块区域变成"死区"，用户不知道发生了什么；
   *    按钮变灰 + 光标禁用态，是明确的"现在不能点"。
   */
  const editing = renaming !== null;

  const canEnrich =
    active === "lyric" || active === "cover" || active === "tags";
  const canRemove = active === "duplicate" || active === "missing";
  const canRename = active === "naming";
  const canAlignMeta = active === "metaname";

  /** 一键对齐「歌名与文件名不同」：有内嵌歌名→改文件名；无内嵌歌名→写文件名进标签 */
  const doAlignMeta = async () => {
    if (aligning) return;
    const ids = selected.size > 0 ? [...selected] : (detail?.items.map((i) => i.id) ?? []);
    if (ids.length === 0) {
      toast.info("这一类没有需要对齐的曲目");
      return;
    }
    setAligning(true);
    try {
      const res = await api.alignMetaNames(ids);
      const parts: string[] = [];
      if (res.renamedFiles > 0) parts.push(`${res.renamedFiles} 个文件名已改为内嵌歌名`);
      if (res.wroteTags > 0) parts.push(`${res.wroteTags} 首已把文件名写入歌名标签`);
      if (res.failed.length > 0) {
        toast.error(
          `${parts.join("，") || "未完成"}；${res.failed.length} 首失败/跳过：${res.failed[0]}`
        );
      } else {
        toast.success(`${parts.join("，") || "已全部对齐"}（原符号全部保留，关联歌词已同步跟随）`);
      }
      await refreshCurrentDim();
    } catch (e) {
      toast.error(`一键对齐失败：${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setAligning(false);
    }
  };
  const canRedownload = active === "quality";

  return (
    <Dialog
      open={open}
      anchor={anchor}
      // 🔴 编辑中拦截所有离场路径（Esc / 点遮罩 / 右上角 ×）。
      //    直接传 onClose 会让 Dim 的 `Escape` 处理器绕开按钮的 disabled，
      //    用户一按 Esc 就把正在编辑的面板丢掉了。
      onClose={() => {
        if (renaming !== null) {
          toast.info("请先在改名面板里点「取消」退出");
          return;
        }
        onClose();
      }}
      title="曲库体检"
      width={980}
      height="min(700px, calc(100dvh - 3rem))"
      bodyClassName="flex flex-col"
      footer={
        <>
          <span className="mr-auto text-[11px] text-ink-3">
            {overview ? `共 ${overview.total} 首` : ""}
            {detail && detail.items.length > 0 ? ` · 本类 ${detail.items.length} 首` : ""}
            {selected.size > 0 ? ` · 已选 ${selected.size}` : ""}
          </span>
          <Button
            variant="ghost"
            size="sm"
            disabled={editing || !detail || detail.items.length === 0}
            onClick={() => void exportCsv()}
            title="把当前分类的问题清单导出为 CSV"
          >
            <Download size={12} /> 导出 CSV
          </Button>
          <Button
            variant="ghost"
            size="sm"
            disabled={editing || loadingOverview}
            onClick={() => void runOverview()}
          >
            {loadingOverview ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
            重新检查
          </Button>
          {/* 忽略本次提醒：不计入红点（持久化已读数量，新增问题仍会重新亮起） */}
          <Button
            variant="ghost"
            size="sm"
            disabled={editing || !overview}
            onClick={() => {
              useApp.getState().dismissHealth();
              toast.info("已忽略本次提醒，新增问题时会再次提示");
            }}
            title="本次提示不再亮红点；之后新增的问题仍会提醒"
          >
            <CheckCheck size={12} /> 忽略本次提醒
          </Button>
          {(canEnrich || canRename) && (
            <Button
              variant="glass"
              size="sm"
              disabled={editing || (detail?.items.length ?? 0) === 0}
              onClick={doManualEdit}
              title="逐首手动编辑歌曲信息（歌名/歌手/专辑/封面/歌词）"
            >
              <PenLine size={13} /> 手动补全
            </Button>
          )}
          {canEnrich && (
            <Button variant="accent" size="sm" disabled={editing} onClick={doEnrich}>
              <Sparkles size={13} />{" "}
              {active === "lyric" ? "补全歌词" : active === "cover" ? "补全封面" : "一键补全"}
            </Button>
          )}
          {canRedownload && (
            <Button
              variant="accent"
              size="sm"
              disabled={editing || redownloading || (detail?.items.length ?? 0) === 0}
              onClick={() => void doRedownload()}
            >
              {redownloading ? (
                <Loader2 size={13} className="animate-spin" />
              ) : (
                <Download size={13} />
              )}
              {redownloading ? "正在加入队列…" : "重下高音质"}
            </Button>
          )}
          {canAlignMeta && (
            <Button
              variant="accent"
              size="sm"
              disabled={editing || aligning || (detail?.items.length ?? 0) === 0}
              onClick={() => void doAlignMeta()}
              title="一键处理选中项（未勾选则处理本类全部）：内嵌歌名非空的改为内嵌歌名；无内嵌歌名的把文件名写入歌名标签（保留所有符号，同名冲突不覆盖）"
            >
              {aligning ? <Loader2 size={13} className="animate-spin" /> : <PenLine size={13} />}
              {aligning ? "正在对齐…" : "一键对齐歌名/文件名"}
            </Button>
          )}
          {canRename && (
            <Button variant="accent" size="sm" disabled={editing} onClick={doRename}>
              <Type size={13} /> 批量改名
            </Button>
          )}
          {canRemove && (
            <Button
              variant="danger"
              size="sm"
              disabled={editing || selected.size === 0}
              onClick={() => void doRemove()}
            >
              <Trash2 size={13} /> 从音乐库移除
            </Button>
          )}
          <Button
            variant="ghost"
            size="sm"
            disabled={editing}
            onClick={onClose}
            title={editing ? "先退出改名（点面板里的「取消」）" : undefined}
          >
            关闭
          </Button>
        </>
      }
    >
      <div className="flex min-h-0 flex-1 gap-3">
        {/* 左：维度。
            编辑期间整体降透明 + 收起指针事件，明确表示"此刻不可切换"。
            用 opacity 而不是隐藏：让用户看到维度列表还在，只是暂时锁住，
            比突然消失更不容易困惑。 */}
        <div
          className={cn(
            "scroll-thin w-[210px] shrink-0 overflow-y-auto pr-1 transition-opacity duration-200",
            editing && "pointer-events-none opacity-40"
          )}
          aria-disabled={editing}
        >
          {!overview && loadingOverview && (
            <div className="flex flex-col items-center gap-2 py-10 text-ink-3">
              <Loader2 size={18} className="animate-spin" />
              <p className="text-[11.5px]">正在扫描音乐库…</p>
            </div>
          )}
          {/* 问题维度：只列有问题的维度（不带计数，计数在右侧表头显示），
              与下面的「全部歌曲」信息入口用分隔线分开 */}
          {overview?.dims
            .filter((d) => d.key !== "all")
            .map((d) => (
              <button
                key={d.key}
                disabled={editing}
                onClick={() => void loadDetail(d.key)}
                className={cn(
                  "mb-1 flex w-full items-center gap-2 rounded-[11px] px-2.5 py-2 text-left transition-colors disabled:cursor-not-allowed",
                  active === d.key ? "bg-white/80 text-ink shadow-[0_6px_16px_-12px_rgba(30,32,80,0.6)]" : "text-ink-2 hover:bg-white/55"
                )}
              >
                <span className={cn("shrink-0", d.count > 0 ? "text-accent-deep" : "text-ink-3/60")}>
                  {DIM_ICON[d.key]}
                </span>
                <span className="min-w-0 flex-1 truncate text-[12px] font-semibold">{d.label}</span>
                <span
                  className={cn(
                    "shrink-0 rounded-full px-1.5 text-[10px] font-bold tabular-nums",
                    d.count > 0 ? "bg-[rgba(240,67,92,0.12)] text-[#B71F35]" : "text-ink-3/60"
                  )}
                >
                  {d.count}
                </span>
              </button>
            ))}
          {overview?.dims.some((d) => d.key === "all") && (
            <>
              <div className="my-2 h-px bg-[var(--line)]" />
              {overview.dims
                .filter((d) => d.key === "all")
                .map((d) => (
                  <button
                    key={d.key}
                    disabled={editing}
                    onClick={() => void loadDetail(d.key)}
                    className={cn(
                      "flex w-full items-center gap-2 rounded-[11px] px-2.5 py-2 text-left transition-colors disabled:cursor-not-allowed",
                      active === d.key
                        ? "bg-white/80 text-ink shadow-[0_6px_16px_-12px_rgba(30,32,80,0.6)]"
                        : "text-ink-2 hover:bg-white/55"
                    )}
                  >
                    <span className="shrink-0 text-ink-3/70">{DIM_ICON[d.key]}</span>
                    <span className="min-w-0 flex-1 truncate text-[12px] font-semibold">{d.label}</span>
                  </button>
                ))}
            </>
          )}
        </div>

        {/* 右：明细 / 改名面板 */}
        {renaming ? (
          <div className="flex min-h-0 min-w-0 flex-1 flex-col rounded-inner border border-white/60 bg-white/40 p-2.5">
            <div className="mb-1.5 flex shrink-0 items-center gap-2">
              <Type size={13} className="text-accent-deep" />
              <p className="text-[12px] font-semibold text-ink">批量改名</p>
              <p className="text-[10.5px] text-ink-3">共 {renaming.length} 首</p>
            </div>
            <RenamePanel
              ids={renaming}
              onDone={() => void refreshCurrentDim()}
              onClose={() => setRenaming(null)}
            />
          </div>
        ) : (
        <div className="flex min-h-0 min-w-0 flex-1 flex-col rounded-inner border border-white/60 bg-white/40">
          <div className="flex shrink-0 items-center gap-2 border-b border-[var(--line)] px-3 py-2 text-[10px] font-semibold text-ink-3">
            {active !== "all" && (
              <input
                type="checkbox"
                checked={allPicked}
                onChange={toggleAll}
                disabled={!detail || detail.items.length === 0}
                className="h-3.5 w-3.5 accent-[var(--accent)]"
              />
            )}
            <span className={cn("min-w-0", active === "all" ? "flex-[1]" : "flex-1")}>曲目</span>
            {(() => {
              // 数量统计挪到表头（原来在左侧维度按钮上，和"有问题"混在一起看不出来）
              const dim = overview?.dims.find((d) => d.key === active);
              const n = detail?.items.length ?? dim?.count ?? 0;
              return n > 0 ? (
                <span
                  className={cn(
                    "shrink-0 rounded-full px-1.5 text-[10px] font-bold tabular-nums",
                    active === "all"
                      ? "bg-black/5 text-ink-3"
                      : "bg-[rgba(240,67,92,0.12)] text-[#B71F35]"
                  )}
                  title={active === "all" ? "曲库总歌曲数" : "该维度的问题数"}
                >
                  {n} 首
                </span>
              ) : null;
            })()}
            <span
              className={cn(
                "shrink-0 text-right",
                active === "all" ? "flex-[1.4]" : "w-[240px]"
              )}
            >
              {active === "all" ? "详细信息" : "问题"}
            </span>
          </div>
          {active === "metaname" && (
            <div className="shrink-0 border-b border-[var(--line)] bg-white/25 px-3 py-1.5 text-[10.5px] leading-relaxed text-ink-3">
              规则：内嵌歌名非空且与文件名不同 → 点下方「一键对齐」把文件名改为内嵌歌名；无内嵌歌名 → 把音频文件名原样写进歌名标签。所有括号/下划线等符号原样保留（命名规范归「命名不规范」维度管）。
            </div>
          )}
          <div className="scroll-thin min-h-0 flex-1 overflow-y-auto p-1.5">
            {loadingDetail && (
              <div className="flex h-full items-center justify-center gap-2 text-ink-3">
                <Loader2 size={16} className="animate-spin" />
                <span className="text-[11.5px]">读取中…</span>
              </div>
            )}
            {!loadingDetail && detail && detail.items.length === 0 && (
              <div className="flex h-full flex-col items-center justify-center gap-1.5 text-center">
                <Stethoscope size={20} className="text-ink-3/50" strokeWidth={1.6} />
                <p className="text-[12px] font-medium text-ink-2">这一类没有问题</p>
              </div>
            )}
            {!loadingDetail &&
              detail?.items.map((it) => (
                <IssueRow
                  key={it.id}
                  item={it}
                  picked={selected.has(it.id)}
                  onToggle={() => toggle(it.id)}
                  verbosePath={active === "duplicate" || active === "missing" || active === "metaname"}
                  showCheckbox={active !== "all"}
                />
              ))}
            {!loadingDetail && !detail && (
              <div className="flex h-full flex-col items-center justify-center gap-1.5 text-center">
                <Stethoscope size={20} className="text-ink-3/50" strokeWidth={1.6} />
                <p className="text-[12px] font-medium text-ink-2">左边选一个维度</p>
              </div>
            )}
          </div>
        </div>
        )}
      </div>
    </Dialog>
  );
}

/** 人类可读的文件大小 */
function fmtSize(bytes: number): string {
  if (!bytes) return "—";
  const mb = bytes / 1024 / 1024;
  if (mb >= 1) return `${mb.toFixed(1)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

/** 人类可读的时长 */
function fmtDur(ms: number): string {
  if (!ms) return "—";
  const total = Math.round(ms / 1000);
  const m = Math.floor(total / 60);
  const sec = total % 60;
  return `${m}:${String(sec).padStart(2, "0")}`;
}

function IssueRow({
  item,
  picked,
  onToggle,
  verbosePath,
  showCheckbox = true,
}: {
  item: HealthIssue;
  picked: boolean;
  onToggle(): void;
  /** 重复曲目/缺失文件等需要看清"到底是哪个文件"的维度，
   *  多显示一行完整路径 + 大小 + 时长。 */
  verbosePath?: boolean;
  /** 「全部歌曲」是信息维度，不参与勾选/批量操作 → 不渲染复选框、不响应点击 */
  showCheckbox?: boolean;
}) {
  return (
    <div
      onClick={showCheckbox ? onToggle : undefined}
      className={cn(
        "mb-0.5 flex items-start gap-2 rounded-[9px] px-1.5 py-1.5 transition-colors",
        showCheckbox ? "cursor-pointer" : "",
        picked ? "bg-white/70" : "hover:bg-white/40"
      )}
    >
      {showCheckbox && (
        <input
          type="checkbox"
          checked={picked}
          onChange={onToggle}
          onClick={(e) => e.stopPropagation()}
          className="mt-0.5 h-3.5 w-3.5 shrink-0 accent-[var(--accent)]"
        />
      )}
      <div className="min-w-0 flex-1" title={item.path}>
        <div className="flex min-w-0 items-center gap-1.5">
          <p className="min-w-0 truncate text-[12px] font-semibold text-ink">{item.title}</p>
          {item.online && (
            <span className="flex shrink-0 items-center gap-0.5 rounded-full bg-accent/12 px-1.5 py-[1px] text-[8.5px] font-semibold leading-none text-accent-deep">
              在线
            </span>
          )}
        </div>
        <p className="truncate text-[10px] text-ink-3">{item.artist || "未知歌手"}</p>
        {verbosePath && (
          <>
            {/* 完整路径：重复曲目必须看到它在哪个文件夹，
                否则根本无法判断该留哪一个 */}
            <p className="mt-0.5 break-all text-[9.5px] leading-snug text-ink-3/85">
              {item.path}
            </p>
            <p className="mt-0.5 flex items-center gap-2 text-[9.5px] font-semibold tabular-nums text-ink-3">
              <span>{fmtSize(item.size)}</span>
              <span className="text-ink-3/40">·</span>
              <span>{fmtDur(item.duration)}</span>
            </p>
          </>
        )}
      </div>
      {item.meta ? (
        <MetaCell meta={item.meta} duration={item.duration} size={item.size} path={item.path} />
      ) : (
        <span
          className="w-[240px] shrink-0 break-words text-[10.5px] leading-snug text-[#8a6412]"
          title={item.detail}
        >
          {item.detail}
        </span>
      )}
    </div>
  );
}

/** 「全部歌曲」维度的详细信息栏：横向铺开的字段流（不再三行挤成一堆）。
 *  每个字段是一个小「标签 + 值」块，排不开自动换行；整行宽度占满右侧列。 */
function MetaCell({
  meta,
  duration,
  size,
  path,
}: {
  meta: import("@/lib/types").HealthIssueMeta;
  duration: number;
  size: number;
  path: string;
}) {
  const bits = meta.bitsPerSample > 0 ? `${meta.bitsPerSample}bit` : "";
  const rate = meta.sampleRate > 0 ? `${(meta.sampleRate / 1000).toFixed(1)}kHz` : "";
  const br = meta.bitrate > 0 ? `${meta.bitrate}kbps` : "";
  const ch = meta.channels > 0 ? `${meta.channels}ch` : "";
  const spec = [meta.format, br, rate, bits, ch].filter(Boolean).join(" · ") || "无音频信息";
  const extra = [
    meta.album ? `专辑：${meta.album}` : "",
    meta.genre ? `流派：${meta.genre}` : "",
    meta.year ? `年份：${meta.year}` : "",
    meta.trackNo ? `音轨：${meta.trackNo}` : "",
  ].filter(Boolean);
  const flags = [
    meta.hasCover ? "有封面" : "无封面",
    meta.hasLyric ? "有歌词" : "无歌词",
    meta.lossless ? "无损" : "有损",
  ];
  // 单条字段：标签淡 + 值实，横向排布时自动换行
  const chip = (label: string, value: string) => (
    <span key={label} className="inline-flex items-baseline gap-1 whitespace-nowrap">
      <span className="text-[9px] font-medium text-ink-3/70">{label}</span>
      <span className="text-[10px] font-semibold text-ink-2">{value}</span>
    </span>
  );
  return (
    <div
      className="flex min-w-0 flex-[1.4] flex-wrap items-center gap-x-3 gap-y-1 text-[10px] leading-snug"
      title={path}
    >
      <span className="text-[10px] font-semibold tabular-nums text-ink-2">{spec}</span>
      <span className="inline-flex items-center gap-2 text-[10px] font-semibold tabular-nums text-ink-3">
        <span>{fmtDur(duration)}</span>
        <span className="text-ink-3/40">·</span>
        <span>{fmtSize(size)}</span>
      </span>
      {flags.map((f) => (
        <span key={f} className="inline-flex items-center gap-1 whitespace-nowrap">
          <span className="text-ink-3/40">·</span>
          <span className="text-[10px] text-ink-3">{f}</span>
        </span>
      ))}
      {extra.map((e) => chip(e.slice(0, 3), e.slice(3) || "—"))}
    </div>
  );
}
