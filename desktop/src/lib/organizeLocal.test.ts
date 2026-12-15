import { describe, it, expect } from "vitest";
import {
  REQUEST_HISTORY_KEY,
  REQUEST_HISTORY_MAX,
  addRequestHistory,
  backendErrorMessage,
  canOrganizeLocally,
  isSameFolder,
  doneReasonNoteKey,
  isCancelledError,
  isNoModelError,
  llmErrorMessage,
  loadRequestHistory,
  lowRamActiveModel,
  progressMessage,
  saveRequestHistory,
} from "./organizeLocal";

/** i18n の代わり: キーと引数をそのまま文字列にする。 */
const t = (key: string, opts?: Record<string, unknown>) => (opts ? `${key}${JSON.stringify(opts)}` : key);

/** 読み書きを記録する localStorage 互換。 */
function memoryStorage(init: Record<string, string> = {}) {
  const data = new Map(Object.entries(init));
  return {
    data,
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
  };
}

const throwing = {
  getItem: () => {
    throw new Error("denied");
  },
  setItem: () => {
    throw new Error("denied");
  },
};

describe("canOrganizeLocally", () => {
  it("ローカルの絶対パスだけを対象にする", () => {
    expect(canOrganizeLocally("C:\\Users\\me\\Downloads")).toBe(true);
    expect(canOrganizeLocally("/home/me/Downloads")).toBe(true);
    expect(canOrganizeLocally("\\\\server\\share\\docs")).toBe(true);
  });

  it("ホーム・仮想パス・相対パスは対象外", () => {
    expect(canOrganizeLocally("")).toBe(false);
    expect(canOrganizeLocally("archive://C:\\a.zip!/x")).toBe(false);
    expect(canOrganizeLocally("mtp://device/storage")).toBe(false);
    expect(canOrganizeLocally("gdrive://root")).toBe(false);
    expect(canOrganizeLocally("relative/dir")).toBe(false);
  });
});

describe("isSameFolder", () => {
  it("区切り文字と末尾の区切りの違いは同じとみなす", () => {
    expect(isSameFolder("C:\\Users\\me\\Downloads", "C:/Users/me/Downloads/")).toBe(true);
    expect(isSameFolder("/home/me/dl/", "/home/me/dl")).toBe(true);
    expect(isSameFolder("/", "/")).toBe(true);
  });

  it("別のフォルダは違う", () => {
    expect(isSameFolder("/home/me/dl", "/home/me/dl2")).toBe(false);
    expect(isSameFolder("/home/me/dl", "/home/me")).toBe(false);
    expect(isSameFolder("C:\\a", "D:\\a")).toBe(false);
  });
});

describe("lowRamActiveModel", () => {
  const m = (name: string, active: boolean, ramOk: boolean) => ({ name, minRamGb: 32, active, ramOk });
  it("使用中のモデルのメモリが足りないときだけ返す", () => {
    expect(lowRamActiveModel([m("a", false, false), m("b", true, true)])).toBeNull();
    expect(lowRamActiveModel([m("a", false, true), m("b", true, false)])?.name).toBe("b");
    expect(lowRamActiveModel([])).toBeNull();
  });
});

describe("backendErrorMessage", () => {
  it("llm.error.* は翻訳し、それ以外はそのまま返す", () => {
    expect(backendErrorMessage("llm.error.inUse", t)).toBe("llm.error.inUse");
    expect(backendErrorMessage("llm.error.internal:x", t)).toBe('llm.error.internal{"detail":"x"}');
    expect(backendErrorMessage("permission denied", t)).toBe("permission denied");
    expect(backendErrorMessage(new Error("boom"), t)).toBe("Error: boom");
  });
});

describe("llmErrorMessage", () => {
  it("詳細の無いキーは翻訳する", () => {
    expect(llmErrorMessage("llm.error.busy", t)).toBe("llm.error.busy");
    expect(llmErrorMessage("llm.error.invalidFolder", t)).toBe("llm.error.invalidFolder");
  });

  it("詳細つきのキーは詳細を渡して翻訳する", () => {
    expect(llmErrorMessage("llm.error.loadFailed:out of memory: x", t)).toBe(
      'llm.error.loadFailed{"detail":"out of memory: x"}',
    );
    expect(llmErrorMessage("llm.error.internal:panic", t)).toBe('llm.error.internal{"detail":"panic"}');
    expect(llmErrorMessage("llm.error.cpuUnsupported:AVX2, FMA", t)).toBe(
      'llm.error.cpuUnsupported{"detail":"AVX2, FMA"}',
    );
  });

  it("知らないエラーは internal として詳細に入れる", () => {
    expect(llmErrorMessage("command not found", t)).toBe('llm.error.internal{"detail":"command not found"}');
    expect(llmErrorMessage(new Error("boom"), t)).toBe('llm.error.internal{"detail":"Error: boom"}');
    expect(llmErrorMessage("llm.error.somethingNew", t)).toBe('llm.error.internal{"detail":"llm.error.somethingNew"}');
  });

  it("モデル未設定・キャンセルを見分ける", () => {
    expect(isNoModelError("llm.error.noModel")).toBe(true);
    expect(isNoModelError("llm.error.busy")).toBe(false);
    expect(isCancelledError("llm.error.cancelled")).toBe(true);
    expect(isCancelledError(new Error("llm.error.cancelled"))).toBe(false);
  });
});

describe("doneReasonNoteKey", () => {
  it("最後まで終えたときは注記しない", () => {
    expect(doneReasonNoteKey("finished")).toBeNull();
    expect(doneReasonNoteKey(null)).toBeNull();
  });

  it("途中で終えた理由ごとの注記", () => {
    expect(doneReasonNoteKey("maxSteps")).toBe("organizeRequest.partial.maxSteps");
    expect(doneReasonNoteKey("timeout")).toBe("organizeRequest.partial.timeout");
    expect(doneReasonNoteKey("repeatedError")).toBe("organizeRequest.partial.repeatedError");
    expect(doneReasonNoteKey("contextFull")).toBe("organizeRequest.partial.contextFull");
    expect(doneReasonNoteKey("unknownReason")).toBe("organizeRequest.partial.other");
  });
});

describe("progressMessage", () => {
  it("段階ごとの表示", () => {
    expect(progressMessage({ kind: "loading", model: "gpt-oss-20b" }, t)).toBe(
      'organizeRequest.progress.loading{"model":"gpt-oss-20b"}',
    );
    expect(progressMessage({ kind: "step", n: 3, tool: "add_rule", summary: "画像 → 画像/" }, t)).toBe(
      'organizeRequest.progress.step{"n":3,"tool":"add_rule","summary":"画像 → 画像/"}',
    );
    expect(progressMessage({ kind: "retry", n: 2, error: "bad json" }, t)).toBe(
      'organizeRequest.progress.retry{"n":2,"error":"bad json"}',
    );
    expect(progressMessage({ kind: "done", reason: "finished" }, t)).toBe("organizeRequest.progress.done");
  });
});

describe("依頼文の履歴", () => {
  it("新しいものを先頭に、重複を除いて最大件数まで残す", () => {
    let h: string[] = [];
    for (const r of ["a", "b", "c", "d", "e", "f"]) h = addRequestHistory(h, r);
    expect(h).toEqual(["f", "e", "d", "c", "b"]);
    expect(h).toHaveLength(REQUEST_HISTORY_MAX);
    expect(addRequestHistory(h, "c")).toEqual(["c", "f", "e", "d", "b"]);
  });

  it("前後の空白を除き、空の依頼は残さない", () => {
    expect(addRequestHistory(["a"], "  b  ")).toEqual(["b", "a"]);
    expect(addRequestHistory(["a"], "   ")).toEqual(["a"]);
  });

  it("保存して読み戻せる", () => {
    const s = memoryStorage();
    saveRequestHistory(["x", "y"], s);
    expect(JSON.parse(s.data.get(REQUEST_HISTORY_KEY)!)).toEqual(["x", "y"]);
    expect(loadRequestHistory(s)).toEqual(["x", "y"]);
  });

  it("壊れた値・文字列以外は捨てて読む", () => {
    expect(loadRequestHistory(memoryStorage({ [REQUEST_HISTORY_KEY]: "{bad" }))).toEqual([]);
    expect(loadRequestHistory(memoryStorage({ [REQUEST_HISTORY_KEY]: '{"a":1}' }))).toEqual([]);
    expect(
      loadRequestHistory(memoryStorage({ [REQUEST_HISTORY_KEY]: '["a", 1, "", "b", "c", "d", "e", "f"]' })),
    ).toEqual(["a", "b", "c", "d", "e"]);
  });

  it("ストレージが使えなくても例外を出さない", () => {
    expect(loadRequestHistory(throwing)).toEqual([]);
    expect(() => saveRequestHistory(["a"], throwing)).not.toThrow();
    expect(loadRequestHistory(null)).toEqual([]);
    expect(() => saveRequestHistory(["a"], null)).not.toThrow();
  });
});
