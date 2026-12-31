import type { UpdateInfo } from "./api";

export interface UpdateTarget {
  url: string;
  portable: boolean;
  sha256: string;
}

/// 按当前版本形态选更新包：便携版优先压缩包，没有便携包或安装版则用安装包。
/// 把选择逻辑收在一处，避免自动下载与设置页各自判断导致便携版拿到安装包。
export function resolveUpdateTarget(info: UpdateInfo, portable: boolean): UpdateTarget {
  if (portable && info.portable_url.trim()) {
    return {
      url: info.portable_url.trim(),
      portable: true,
      sha256: (info.portable_sha256 ?? "").trim(),
    };
  }
  return {
    url: info.url.trim(),
    portable: false,
    sha256: (info.sha256 ?? "").trim(),
  };
}

export const UPDATE_JOB_PREFIX = "launcher-update:";

export function updateJobKey(version: string, url: string) {
  return `${UPDATE_JOB_PREFIX}${version}:${url}`;
}

export function isUpdateJobKey(key?: string | null) {
  return !!key && key.startsWith(UPDATE_JOB_PREFIX);
}
