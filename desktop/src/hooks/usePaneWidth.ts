import { useEffect, useState, type RefObject } from "react";

/**
 * ペインの実幅を購読する。分割数を増やすと 1 ペインが数百 px まで狭くなり、
 * ツールバー・フィルタチップ・列がそのままでは収まらないため、
 * 「ウィンドウ幅」ではなく「このペインの幅」で見た目を切り替える必要がある。
 *
 * ResizeObserver なので、分割の追加・削除だけでなくスプリッタのドラッグにも追従する。
 */
export function usePaneWidth(ref: RefObject<HTMLElement | null>): number {
  // 初期値は「広い」扱い。測る前に一瞬コンパクト表示になってちらつくのを防ぐ。
  const [width, setWidth] = useState(Number.POSITIVE_INFINITY);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (typeof ResizeObserver === "undefined") return;

    const observer = new ResizeObserver((entries) => {
      const w = entries[0]?.contentRect.width;
      if (typeof w === "number") {
        // 小数のゆらぎで再レンダーが走らないよう整数に丸める。
        setWidth((prev) => (Math.round(prev) === Math.round(w) ? prev : w));
      }
    });
    observer.observe(el);
    setWidth(el.getBoundingClientRect().width);
    return () => observer.disconnect();
  }, [ref]);

  return width;
}

/**
 * ペイン幅から決まる密度。
 *  - comfortable: 通常（ラベル付きチップ・全ツールバー）
 *  - compact:     チップをアイコンのみに、副次的なツールバーを畳む
 *  - minimal:     さらに詰める（3×4 分割のような極端に狭いペイン）
 *
 * 閾値は実測から決めている。フィルタチップ 7 個をラベル付きで並べると
 * 約 460px 必要で、それを割ると末尾のラベルが切れて読めなくなる。
 */
export type PaneDensity = "comfortable" | "compact" | "minimal";

export function paneDensity(width: number): PaneDensity {
  if (width < 320) return "minimal";
  if (width < 480) return "compact";
  return "comfortable";
}

/** 一覧上部のツールバー（検索欄・フィルタチップ・操作ボタンの 1 行）の畳み方。 */
export type ToolbarLayout = {
  /** フィルタチップ: ラベル付き / アイコンのみ / 畳む（ボタンで 2 行目に開く） */
  chips: "labels" | "icons" | "folded";
  /** 副次ボタン（ツリーマップ・ペイン同期） */
  showSecondary: boolean;
  /** 新規フォルダ/ファイル */
  showCreate: boolean;
};

/**
 * 1 行に全部を並べるため、列などの密度（paneDensity）とは別の閾値を使う。
 * アイコン 1.5 倍（ボタン 1 個あたり約 28px）を前提にした値:
 *  - 1040px: ラベル付きチップ（約 600px）と検索欄・操作ボタンが並ぶ下限
 *  - 640px:  アイコンのみのチップ（約 280px）でも検索欄を潰さない下限
 *  - 400px:  副次ボタンまで出して検索欄が約 100px 残る下限
 *  - 320px:  新規作成まで出せる下限（右クリックと ⌘N でも作成できる）
 */
export function toolbarLayout(width: number): ToolbarLayout {
  return {
    chips: width >= 1040 ? "labels" : width >= 640 ? "icons" : "folded",
    showSecondary: width >= 400,
    showCreate: width >= 320,
  };
}
