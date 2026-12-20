import { useEffect, useMemo, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { FileEntry } from "../../types/fs";
import FileIcon from "./FileIcon";
import { fileIconSpec } from "./fileIconSpec";
import { requestThumbnail, peekThumbnail, dropThumbnailMemo, thumbnailEdgeFor, type ThumbEdge } from "../../lib/thumbnail";
import { requestFolderPreview, peekFolderPreview, type FolderPreview, type FolderPreviewItem } from "../../lib/folderPreview";

type Props = {
  entry: FileEntry;
  size: number;
  isSelected: boolean;
  /** グリッドのスクロール親。null のときは可視判定をせず即要求する。 */
  scrollRoot: HTMLElement | null;
  /** 隠しファイルも中身として数えるか（一覧の「隠しファイルを表示」に合わせる）。 */
  includeHidden: boolean;
};

// key は結果がどの path+mtime+includeHidden のものか。entry が変わった直後に古い結果を出さないために持つ。
type Loaded = { key: string; preview: FolderPreview };

/** プレビュー項目から FileIcon に渡す FileEntry 相当を作る（種類アイコンの判定にしか使わない）。 */
function itemToEntry(folderPath: string, item: FolderPreviewItem): FileEntry {
  const sep = folderPath.includes("\\") && !folderPath.includes("/") ? "\\" : "/";
  const base = folderPath.endsWith(sep) ? folderPath.slice(0, -1) : folderPath;
  return {
    name: item.name,
    path: `${base}${sep}${item.name}`,
    isDir: item.isDir,
    isSymlink: false,
    isHidden: item.name.startsWith("."),
    size: 0,
    modified: null,
    extension: item.extension,
    created: null,
    permissions: null,
  };
}

/** タイルサイズに応じて前面に並べるチップの最大数。 */
function maxChips(size: number, hasCover: boolean): number {
  if (size < 72) return 2;
  return hasCover ? 3 : 4;
}

type Cover = FolderPreview["covers"][number];

/**
 * 用紙のうち前面に隠れない上側の割合（用紙は 15%〜76%、前面は 64% から下）。
 * 2〜3 枚並べるときは区画をこの範囲に収め、下の画像が前面に隠れないようにする。
 */
const COVER_VISIBLE = "80%";

/**
 * 代表画像 1 枚分。既存のサムネイルキャッシュ（Rust 生成）を要求して表示し、
 * キャッシュファイルが消えていて読み込みに失敗したときは 1 回だけ再生成させる。
 */
function CoverImage({ cover, edge }: { cover: Cover; edge: ThumbEdge }) {
  const [coverSrc, setCoverSrc] = useState<{ id: string; src: string } | null>(null);
  const [coverNonce, setCoverNonce] = useState(0);
  const healedRef = useRef<string | null>(null);
  const coverId = `${cover.path}\0${cover.modified}\0${edge}`;
  useEffect(() => {
    let cancelled = false;
    const exact = peekThumbnail(cover.path, cover.modified, edge);
    if (exact) {
      setCoverSrc({ id: coverId, src: exact });
      return;
    }
    requestThumbnail(cover.path, cover.modified, edge).then((cachePath) => {
      if (cancelled || !cachePath) return;
      setCoverSrc({ id: coverId, src: cachePath });
    });
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [coverId, coverNonce]);

  const imgSrc = coverSrc && coverSrc.id === coverId ? coverSrc.src : null;
  if (!imgSrc) return null;

  const handleError = () => {
    // キャッシュファイルが消えていた場合に 1 回だけ再生成させる。
    if (healedRef.current === coverId) {
      setCoverSrc(null);
      return;
    }
    healedRef.current = coverId;
    dropThumbnailMemo(cover.path, cover.modified, 256);
    dropThumbnailMemo(cover.path, cover.modified, 512);
    setCoverSrc(null);
    setCoverNonce((n) => n + 1);
  };

  return (
    <img
      src={coverNonce > 0 ? `${convertFileSrc(imgSrc)}?v=${coverNonce}` : convertFileSrc(imgSrc)}
      alt=""
      className="w-full h-full object-cover"
      draggable={false}
      decoding="async"
      style={{ pointerEvents: "none" }}
      onLoad={() => { healedRef.current = null; }}
      onError={handleError}
    />
  );
}

/**
 * グリッド表示のフォルダ。タブ付きのフォルダ型を保ったまま、中身の種類アイコンと
 * 代表画像（あれば最大 3 枚）を見せる。可視範囲に近づいてから要求し、読み込み中・空・失敗時は
 * 従来どおりのフォルダアイコンを出す。
 */
export default function FolderThumbnail({ entry, size, isSelected, scrollRoot, includeHidden }: Props) {
  const key = `${entry.path}\0${entry.modified}\0${includeHidden ? 1 : 0}`;
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const hostRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let cancelled = false;
    let observer: IntersectionObserver | null = null;

    const start = () => {
      const hit = peekFolderPreview(entry.path, entry.modified, includeHidden);
      if (hit) {
        setLoaded({ key, preview: hit });
        return;
      }
      requestFolderPreview(entry.path, entry.modified, includeHidden).then((preview) => {
        if (cancelled || !preview) return;
        setLoaded({ key, preview });
      });
    };

    const el = hostRef.current;
    if (!scrollRoot || !el || typeof IntersectionObserver === "undefined") {
      start();
    } else {
      observer = new IntersectionObserver(
        (entries) => {
          if (entries.some((e) => e.isIntersecting)) {
            observer?.disconnect();
            observer = null;
            start();
          }
        },
        { root: scrollRoot, rootMargin: "200px", threshold: 0 },
      );
      observer.observe(el);
    }
    return () => {
      cancelled = true;
      observer?.disconnect();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, scrollRoot]);

  const preview = loaded && loaded.key === key ? loaded.preview : null;
  const covers = preview?.covers ?? [];
  const hasCover = covers.length > 0;

  // 代表画像は既存のサムネイルキャッシュ（Rust 生成）を使う。紙の幅はタイルの約 8 割
  // （複数枚でも段は共通にして単純にする）。
  const edge = thumbnailEdgeFor(size * 0.8, (typeof window !== "undefined" && window.devicePixelRatio) || 1);

  const items = preview?.items ?? [];
  const chipEntries = useMemo(() => {
    // 同じ見た目のアイコンが並んでも手がかりにならないので、アイコン種別で重複を除く
    // （jpg と png など、拡張子は違っても同じアイコンになるもの）。代表画像があるときは
    // 画像アイコンも重ねて出さない。
    const seen = new Set<string>(hasCover ? ["image"] : []);
    const out: FileEntry[] = [];
    for (const it of items) {
      const e = itemToEntry(entry.path, it);
      const kind = fileIconSpec(e).name;
      if (seen.has(kind)) continue;
      seen.add(kind);
      out.push(e);
    }
    return out.slice(0, maxChips(size, hasCover));
  },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [preview, size, entry.path],
  );

  const plainIcon = <FileIcon entry={entry} isSelected={isSelected} size={Math.round(size * 0.42)} />;

  // 空・読めないフォルダ・読み込み中は従来どおりのフォルダアイコン。
  const showRich = !!preview && (hasCover || items.length > 0);
  if (!showRich) {
    return (
      <div ref={hostRef} className="w-full h-full flex items-center justify-center">
        {plainIcon}
      </div>
    );
  }

  // チップは前面の幅に収まる大きさにする（並べる数が多い・タイルが小さいときは縮める）。
  const gap = Math.max(2, Math.round(size * 0.025));
  const padX = Math.max(3, Math.round(size * 0.05));
  const frontW = size * 0.88;
  const n = Math.max(1, chipEntries.length);
  const chip = Math.max(12, Math.min(Math.round(size * 0.2), Math.floor((frontW - padX * 2 - gap * (n - 1)) / n)));
  const radius = Math.max(2, Math.round(size * 0.04));
  // 用紙内の代表画像の区切り。隙間から白い用紙の背景が覗く。
  const coverGap = Math.max(1, Math.round(size * 0.01));
  const accent = "var(--kf-accent)";
  const back = "color-mix(in srgb, var(--kf-accent) 70%, black)";

  return (
    <div ref={hostRef} className="relative w-full h-full" style={{ pointerEvents: "none" }}>
      {/* フォルダ本体（タイルの中央に 88% x 78%） */}
      <div className="absolute" style={{ left: "6%", right: "6%", top: "11%", bottom: "11%" }}>
        {/* 背面: タブ */}
        <div
          className="absolute"
          style={{ left: 0, top: 0, width: "40%", height: "16%", backgroundColor: back, borderRadius: `${radius}px ${radius}px 0 0` }}
        />
        {/* 背面: 本体 */}
        <div
          className="absolute"
          style={{ left: 0, right: 0, top: "9%", bottom: 0, backgroundColor: back, borderRadius: `0 ${radius}px ${radius}px ${radius}px` }}
        />
        {/* 用紙: 代表画像（1 枚: 全面 / 2 枚: 左右 / 3 枚: 左に大 + 右に上下 2 枚）。画像が無ければ白い用紙だけ覗かせる */}
        <div
          className="absolute overflow-hidden"
          style={{
            left: "7%", right: "7%", top: "15%", bottom: hasCover ? "24%" : "34%",
            backgroundColor: "color-mix(in srgb, white 94%, transparent)",
            borderRadius: Math.max(1, radius - 1),
            boxShadow: "0 1px 2px rgba(0,0,0,0.35)",
          }}
        >
          {covers.length === 1 && <CoverImage key={covers[0].path} cover={covers[0]} edge={edge} />}
          {covers.length === 2 && (
            <div className="w-full flex" style={{ height: COVER_VISIBLE, gap: coverGap }}>
              {covers.map((c) => (
                <div key={c.path} className="flex-1 min-w-0 h-full overflow-hidden">
                  <CoverImage cover={c} edge={edge} />
                </div>
              ))}
            </div>
          )}
          {covers.length >= 3 && (
            <div className="w-full flex" style={{ height: COVER_VISIBLE, gap: coverGap }}>
              <div className="h-full overflow-hidden" style={{ width: "60%" }}>
                <CoverImage key={covers[0].path} cover={covers[0]} edge={edge} />
              </div>
              <div className="flex-1 min-w-0 h-full flex flex-col" style={{ gap: coverGap }}>
                {covers.slice(1, 3).map((c) => (
                  <div key={c.path} className="flex-1 min-h-0 w-full overflow-hidden">
                    <CoverImage cover={c} edge={edge} />
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
        {/* 前面: アクセント色。上端だけ少し明るく */}
        <div
          className="absolute flex items-center"
          style={{
            left: 0, right: 0, bottom: 0, height: hasCover ? "36%" : "46%",
            background: `linear-gradient(to bottom, color-mix(in srgb, ${accent} 80%, white) 0, ${accent} 12%)`,
            borderRadius: radius,
            boxShadow: "0 -1px 2px rgba(0,0,0,0.25)",
            gap,
            paddingLeft: padX,
            paddingRight: padX,
          }}
        >
          {chipEntries.map((e) => (
            <div
              key={e.name}
              className="flex items-center justify-center shrink-0"
              style={{
                width: chip, height: chip,
                borderRadius: Math.max(3, Math.round(chip * 0.25)),
                backgroundColor: "color-mix(in srgb, white 92%, transparent)",
                boxShadow: "0 1px 2px rgba(0,0,0,0.3)",
              }}
            >
              <FileIcon entry={e} size={Math.round(chip * 0.68)} />
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
