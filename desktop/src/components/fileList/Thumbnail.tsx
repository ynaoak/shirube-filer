import { useEffect, useRef, useState, type ReactNode } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { FileEntry } from "../../types/fs";
import FileIcon from "./FileIcon";
import { IMAGE_EXTS } from "./constants";
import { canThumbnail, requestThumbnail } from "../../lib/thumbnail";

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
  const [state, setState] = useState<State>({ kind: "idle" });
  const [directFailed, setDirectFailed] = useState(false);
  const hostRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setDirectFailed(false);
    if (!generate) return;
    setState({ kind: "idle" });
    let cancelled = false;
    let observer: IntersectionObserver | null = null;

    const start = () => {
      setState({ kind: "loading", key });
      requestThumbnail(entry.path, entry.modified).then((cachePath) => {
        if (cancelled) return;
        setState(cachePath ? { kind: "ready", key, src: cachePath } : { kind: "failed", key });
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
  }, [key, generate, scrollRoot]);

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
        src={convertFileSrc(cur.src)}
        alt={entry.name}
        className="w-full h-full object-cover"
        draggable={false}
        loading="lazy"
        decoding="async"
        onError={() => setState({ kind: "failed", key })}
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
