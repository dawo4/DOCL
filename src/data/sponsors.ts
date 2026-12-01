/// 内置赞助墙名单：远程 `sponsors.json` 拉取失败或为空时用它兜底。
///
/// 平时只需要改仓库根目录的 `sponsors.json`（走 jsDelivr，发版后也能随时更新）；
/// 这里只放少量长期名单，避免离线时关于页一片空白。
///
/// 只写赞助者同意公开的名字/昵称；留言与日期可留空，不写金额。
export interface Sponsor {
  /// 显示名，可用昵称
  name: string;
  /// 可选留言
  message?: string;
  /// 支持时间，YYYY-MM-DD 或 YYYY-MM
  date?: string;
}

export const SPONSORS: Sponsor[] = [];
