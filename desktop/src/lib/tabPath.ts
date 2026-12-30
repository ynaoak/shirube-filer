/** ファイルタブのパスと題名の扱い。 */
import { archiveDisplayName, formatArchivePath, isArchivePath, parseArchivePath } from "./archive";
import { remapPath } from "./pathMetadata";

/** パスから作るタブの題名。 */
export function tabTitle(path: string): string {
  return isArchivePath(path) ? archiveDisplayName(path) : path.split(/[\\/]/).pop() || path;
}

/** 移動/リネームに追従させる。archive:// はディスク上のアーカイブ側だけを付け替える。 */
export function remapTabPath(path: string, from: string, to: string): string {
  if (!isArchivePath(path)) return remapPath(path, from, to);
  const loc = parseArchivePath(path);
  if (!loc) return path;
  const archive = remapPath(loc.archive, from, to);
  return archive === loc.archive ? path : formatArchivePath(archive, loc.inner);
}
