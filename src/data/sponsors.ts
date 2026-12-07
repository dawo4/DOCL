/// 内置赞助墙名单：远程 `sponsors.json` 拉取失败或为空时用它兜底。
///
/// 平时只需要改仓库根目录的 `sponsors.json`（走 jsDelivr，发版后也能随时更新）；
/// 这里只放少量长期名单，避免离线时关于页一片空白。
///
/// 只写赞助者同意公开的名字/昵称；留言与日期可留空，不写金额。
export interface Sponsor {
  /// 显示名，可用昵称；匿名支持者留空
  name: string;
  /// 可选留言
  message?: string;
  /// 支持时间，YYYY-MM-DD 或 YYYY-MM
  date?: string;
  /// iron / gold / diamond；空字符串表示未标注档位
  tier?: "iron" | "gold" | "diamond" | "";
  /// 置顶展示
  pinned?: boolean;
  /// 匿名支持者：前端显示为「匿名支持者」
  anonymous?: boolean;
}

export const SPONSORS: Sponsor[] = [];
