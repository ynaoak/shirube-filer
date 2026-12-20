import { useEffect, useRef, useState, type ReactNode } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { FileEntry } from "../../types/fs";
import FileIcon from "./FileIcon";
import { IMAGE_EXTS } from "./constants";
import { canThumbnail, requestThumbnail, peekThumbnail, dropThumbnailMemo, thumbnailEdgeFor } from "../../lib/thumbnail";
import { APP_EVENTS } from "../../lib/appEvents";

type Props = {
  entry: FileEntry;
  size: number;
  isSelected: boolean;
  /** グリッドのスクロール親。null のときは可視判定をせず即要求する。 */
  scrollRoot: HTMLElement | null;
};

// key は結果がどの path+mtime のものか。entry が変わった直後に古い結果を出さないために持つ。
type State =
  | { kind: "idle" }
  | { kind: "loading"; key: string }
  | { kind: "ready"; key: string; src: string }
  | { kind: "failed"; key: string };

/**
 * グリッド表示のサムネイル。Rust 生成のキャッシュ画像を、可視範囲に近づいてから要求する
 * （グリッドは仮想化されていないため、これが無いと全件分の invoke が一斉に走る）。
 */
export default function Thumbnail({ entry, size, isSelected, scrollRoot }: Props) {
  const ext = (entry.extension ?? "").toLowerCase();
  const generate = canThumbnail(entry);
  // svg / avif は Rust に投げず従来どおり原本を直接表示する。
  const direct = !generate && IMAGE_EXTS.has(ext);

  const key = `${entry.path}\0${entry.modified}`;
  // タイルの物理 px に応じて 256 / 512 のどちらの解像度を要求するか決める。
  const edge = thumbnailEdgeFor(size, (typeof window !== "undefined" && window.devicePixelRatio) || 1);
  const [state, setState] = useState<State>({ kind: "idle" });
  // 再要求のトリガ。手動リフレッシュ・キャッシュ削除後の自己修復で加算する。
  const [reloadNonce, setReloadNonce] = useState(0);
  // 読み込みエラーからの自己修復は 1 回だけ（再生成しても壊れているなら failed にする）。
  const healedRef = useRef<string | null>(null);
  const [directFailed, setDirectFailed] = useState(false);
  const hostRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setDirectFailed(false);
    if (!generate) return;
    // 同じ entry のまま段だけが変わった場合は、表示中の画像を残したまま差し替える
    // （idle に戻すとプレースホルダーが一瞬見えてちらつく）。
    setState((prev) => (prev.kind !== "idle" && prev.key === key ? prev : { kind: "idle" }));
    let cancelled = false;
    let observer: IntersectionObserver | null = null;

    const start = () => {
      // 要求した段が解決済みならそのまま表示、無ければ読み込み済みの 256 段を仮表示に使う。
      const exact = peekThumbnail(entry.path, entry.modified, edge);
      const fallback = edge === 512 ? peekThumbnail(entry.path, entry.modified, 256) : null;
      const interim = exact ?? fallback;
      setState((prev) => {
        if (interim) return { kind: "ready", key, src: interim };
        return prev.kind === "ready" && prev.key === key ? prev : { kind: "loading", key };
      });
      if (exact) return;
      requestThumbnail(entry.path, entry.modified, edge).then((cachePath) => {
        if (cancelled) return;
        setState((prev) => {
          if (cachePath) return { kind: "ready", key, src: cachePath };
          // 512 の生成に失敗しても、表示できている 256 は残す。
          return prev.kind === "ready" && prev.key === key ? prev : { kind: "failed", key };
        });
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
  }, [key, edge, generate, scrollRoot, reloadNonce]);

  // 手動リフレッシュ（invalidateThumbnails）: 自分のパスが対象なら破棄して再要求する。
  useEffect(() => {
    if (!generate) return;
    const onInvalidated = (e: Event) => {
      const paths = (e as CustomEvent<{ paths: string[] }>).detail?.paths ?? [];
      if (!paths.includes(entry.path)) return;
      healedRef.current = null;
      setState({ kind: "idle" });
      setReloadNonce((n) => n + 1);
    };
    window.addEventListener(APP_EVENTS.THUMBNAILS_INVALIDATED, onInvalidated);
    return () => window.removeEventListener(APP_EVENTS.THUMBNAILS_INVALIDATED, onInvalidated);
  }, [generate, entry.path]);

  // キャッシュファイルが自動削除（prune）等で消えていた場合の自己修復。
  // メモを捨てて 1 回だけ再要求すると Rust 側が再生成する。
  const handleCacheImageError = () => {
    const healKey = `${key}\0${edge}`;
    if (healedRef.current === healKey) {
      setState({ kind: "failed", key });
      return;
    }
    healedRef.current = healKey;
    dropThumbnailMemo(entry.path, entry.modified, 256);
    dropThumbnailMemo(entry.path, entry.modified, 512);
    setState({ kind: "idle" });
    setReloadNonce((n) => n + 1);
  };

  const icon = <FileIcon entry={entry} isSelected={isSelected} size={Math.round(size * 0.42)} />;

  if (direct) {
    if (directFailed) return icon;
    return (
      <img
        src={convertFileSrc(entry.path)}
        alt={entry.name}
        className="w-full h-full object-cover"
        // 画像自体のネイティブドラッグを無効化（親タイルの D&D 移動を優先）
        draggable={false}
        loading="lazy"
        decoding="async"
        onError={() => setDirectFailed(true)}
      />
    );
  }

  if (!generate) return icon;

  // 可視判定の対象要素を常に保つため、状態によらずラッパーを描画する。
  const cur = state.kind === "idle" || state.key !== key ? null : state;
  let body: ReactNode;
  if (cur?.kind === "failed") {
    body = icon;
  } else if (cur?.kind === "ready") {
    body = (
      <img
        // 再生成・自己修復後もキャッシュのファイルパスは同じなので、そのままだと WebView が
        // 前の画像をメモリキャッシュから出し続ける。asset プロトコルはクエリを無視して
        // パスだけを読むため、再要求の回数をクエリに付けて URL だけ変える。
        src={reloadNonce > 0 ? `${convertFileSrc(cur.src)}?v=${reloadNonce}` : convertFileSrc(cur.src)}
        alt={entry.name}
        className="w-full h-full object-cover"
        draggable={false}
        loading="lazy"
        decoding="async"
        onLoad={() => { healedRef.current = null; }}
        onError={handleCacheImageError}
      />
    );
  } else {
    // idle / loading: 背景色のみの空タイル（スピナーは出さない）
    body = null;
  }
  return (
    <div
      ref={hostRef}
      className="w-full h-full flex items-center justify-center"
      style={cur?.kind === "ready" || cur?.kind === "failed" ? undefined : { backgroundColor: "var(--kf-bg-tertiary)" }}
    >
      {body}
    </div>
  );
}
