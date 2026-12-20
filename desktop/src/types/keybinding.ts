export type ShortcutAction =
  | "file.selectUp"
  | "file.selectDown"
  | "file.open"
  | "file.navigateUp"
  | "file.rename"
  | "file.delete"
  | "file.refresh"
  | "file.properties"
  | "file.copyPath"
  | "file.revealInExplorer"
  | "file.addBookmark"
  | "clipboard.copy"
  | "clipboard.cut"
  | "clipboard.paste"
  | "search.open"
  | "tab.new"
  | "tab.close"
  | "window.toggleMaximize"
  | "window.maximize"
  | "window.restore";

export type KeyDescriptor = {
  key: string;
  ctrl?: boolean;
  shift?: boolean;
  alt?: boolean;
  meta?: boolean;
  /** このキーを有効にする OS。省略時は全 OS で有効。
   *  meta は macOS では ⌘、Windows では Win キーとして届くため、
   *  同じ「meta+↑」でも OS ごとに意味を分けたい既定バインドで使う。 */
  platform?: "mac" | "nonMac";
};

export type KeyBinding = {
  action: ShortcutAction;
  keys: KeyDescriptor[];
  description: string;
};

export type KeybindingsConfig = {
  version: 1;
  bindings: KeyBinding[];
};
