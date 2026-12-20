import { useTranslation } from "react-i18next";
import { useAddons } from "../../store/addonStore";
import { useOperationQueue } from "../../store/operationQueueStore";
import Icon from "../common/Icon";
import GitIcon from "../common/GitIcon";

export type LeftPanelTab = "tree" | "home" | "bookmark";

type Props = {
  // 左パネル
  showLeftPanel: boolean;
  leftPanelTab: LeftPanelTab;
  onSelectLeftTab: (tab: LeftPanelTab) => void;
  // 右パネル群
  showIndexPanel: boolean;
  onToggleIndexPanel: () => void;
  showTagPanel: boolean;
  onToggleTagPanel: () => void;
  showRulePanel: boolean;
  onToggleRulePanel: () => void;
  showSyncPanel: boolean;
  onToggleSyncPanel: () => void;
  showGrepPanel: boolean;
  onToggleGrepPanel: () => void;
  showQueuePanel: boolean;
  onToggleQueuePanel: () => void;
  showGitPanel: boolean;
  onToggleGitPanel: () => void;
  showTaskPanel: boolean;
  onToggleTaskPanel: () => void;
  showFolderCompare: boolean;
  onToggleFolderCompare: () => void;
  // アドオン
  openAddonId: string | null;
  onToggleAddon: (id: string) => void;
  loadedAddonIds: string[];
  // ユーティリティ
  onOpenSettings: () => void;
};

function QueueBadge() {
  const { items } = useOperationQueue();
  const active = items.filter((i) => i.status === "pending" || i.status === "running").length;
  const errors = items.filter((i) => i.status === "error").length;
  if (active === 0 && errors === 0) return null;
  // 実行中はアクセント色で件数、失敗が残っている場合はエラー色で件数を出し、
  // キューを開かなくても「失敗が残っている」ことに気付けるようにする
  const isError = active === 0 && errors > 0;
  return (
    <span
      className="absolute top-0.5 right-0.5 min-w-[12px] h-[12px] rounded-full flex items-center justify-center"
      style={{
        fontSize: 8,
        backgroundColor: isError ? "var(--kf-error, #ef4444)" : "var(--kf-accent)",
        color: "var(--kf-accent-fg, #fff)",
        lineHeight: 1,
        padding: "0 2px",
      }}
    >
      {isError ? errors : active}
    </span>
  );
}

function ActivityBtn({
  icon,
  iconNode,
  title,
  label,
  active,
  onClick,
  children,
}: {
  /** Material Symbols のリガチャ名（iconNode 指定時は不要） */
  icon?: string;
  /** 自作 SVG など任意のアイコン要素（icon より優先） */
  iconNode?: React.ReactNode;
  title: string;
  /** アイコン下に出す短い英語ラベル（役割がアイコンだけで伝わらないため） */
  label: string;
  active?: boolean;
  onClick: () => void;
  children?: React.ReactNode;
}) {
  return (
    <button
      onClick={onClick}
      title={title}
      aria-label={title}
      aria-pressed={active === undefined ? undefined : active}
      data-active={active ? "true" : undefined}
      className="kf-activity-btn relative flex flex-col items-center justify-center"
    >
      {iconNode ?? <Icon name={icon ?? ""} size={18} />}
      <span className="kf-activity-label">{label}</span>
      {children}
    </button>
  );
}

function Divider() {
  return (
    <div
      className="mx-auto my-1"
      style={{ width: 20, height: 1, backgroundColor: "var(--kf-border)" }}
    />
  );
}

export default function ActivityBar({
  showLeftPanel,
  leftPanelTab,
  onSelectLeftTab,
  showIndexPanel,
  onToggleIndexPanel,
  showTagPanel,
  onToggleTagPanel,
  showRulePanel,
  onToggleRulePanel,
  showSyncPanel,
  onToggleSyncPanel,
  showGrepPanel,
  onToggleGrepPanel,
  showQueuePanel,
  onToggleQueuePanel,
  showGitPanel,
  onToggleGitPanel,
  showTaskPanel,
  onToggleTaskPanel,
  showFolderCompare,
  onToggleFolderCompare,
  openAddonId,
  onToggleAddon,
  loadedAddonIds,
  onOpenSettings,
}: Props) {
  const { t } = useTranslation();
  const { loaded } = useAddons();

  const isLeftTab = (tab: LeftPanelTab) => showLeftPanel && leftPanelTab === tab;

  return (
    <div
      className="flex-shrink-0 flex flex-col items-center py-1 border-r overflow-y-auto overflow-x-hidden kf-scrollbar-none"
      style={{
        width: 60,
        backgroundColor: "var(--kf-bg-secondary)",
        borderColor: "var(--kf-border)",
      }}
    >
      {/* 左パネルタブ */}
      <ActivityBtn
        icon="account_tree"
        title={t("toolbar.fileTree")}
        label="Tree"
        active={isLeftTab("tree")}
        onClick={() => onSelectLeftTab("tree")}
      />
      <ActivityBtn
        icon="storage"
        title={t("toolbar.drive")}
        label="Drives"
        active={isLeftTab("home")}
        onClick={() => onSelectLeftTab("home")}
      />
      <ActivityBtn
        icon="star"
        title={t("toolbar.bookmark")}
        label="Bookmarks"
        active={isLeftTab("bookmark")}
        onClick={() => onSelectLeftTab("bookmark")}
      />

      <Divider />

      {/* 機能パネル */}
      <ActivityBtn
        icon="travel_explore"
        title={t("activityBar.indexSearch")}
        label="Index"
        active={showIndexPanel}
        onClick={onToggleIndexPanel}
      />
      <ActivityBtn
        icon="manage_search"
        title={t("toolbar.fileSearch")}
        label="Search"
        active={showGrepPanel}
        onClick={onToggleGrepPanel}
      />

      <Divider />

      <ActivityBtn
        icon="sell"
        title={t("activityBar.tags")}
        label="Tags"
        active={showTagPanel}
        onClick={onToggleTagPanel}
      />
      <ActivityBtn
        icon="bolt"
        title={t("activityBar.rules")}
        label="Rules"
        active={showRulePanel}
        onClick={onToggleRulePanel}
      />
      <ActivityBtn
        icon="cloud"
        title={t("activityBar.cloudSync")}
        label="Sync"
        active={showSyncPanel}
        onClick={onToggleSyncPanel}
      />

      <Divider />

      <ActivityBtn
        iconNode={<GitIcon size={18} />}
        title="Git"
        label="Git"
        active={showGitPanel}
        onClick={onToggleGitPanel}
      />
      <ActivityBtn
        icon="play_circle"
        title={t("activityBar.tasks")}
        label="Tasks"
        active={showTaskPanel}
        onClick={onToggleTaskPanel}
      />
      <ActivityBtn
        icon="difference"
        title={t("toolbar.folderCompare")}
        label="Compare"
        active={showFolderCompare}
        onClick={onToggleFolderCompare}
      />
      <ActivityBtn
        icon="queue"
        title={t("toolbar.queue")}
        label="Queue"
        active={showQueuePanel}
        onClick={onToggleQueuePanel}
      >
        <QueueBadge />
      </ActivityBtn>

      {/* アドオン */}
      {loadedAddonIds.map((id) => {
        const info = loaded.get(id)?.info;
        if (!info) return null;
        return (
          <ActivityBtn
            key={id}
            icon="extension"
            title={info.meta.description}
            label={info.meta.name}
            active={openAddonId === id}
            onClick={() => onToggleAddon(id)}
          />
        );
      })}

      {/* スペーサー */}
      <div className="flex-1" />

      {/* ユーティリティ */}
      <ActivityBtn
        icon="settings"
        title={t("toolbar.settings")}
        label="Settings"
        onClick={onOpenSettings}
      />
    </div>
  );
}
