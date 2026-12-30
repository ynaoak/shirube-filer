import { confirmDialog } from "../../lib/confirmDialog";

type ConfirmRemoval = (message: string) => Promise<boolean>;

/**
 * クラウド接続は、確認ポップアップで決定された場合にだけ削除する。
 */
export async function confirmConnectionRemoval(
  message: string,
  remove: () => void,
  confirmRemoval: ConfirmRemoval = (m) => confirmDialog({ message: m, danger: true }),
) {
  if ((await confirmRemoval(message)) !== true) return;
  remove();
}
