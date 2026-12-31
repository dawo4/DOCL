import { describe, expect, it } from "vitest";
import type { UpdateInfo } from "./api";
import { isUpdateJobKey, resolveUpdateTarget, updateJobKey } from "./update";

function info(overrides: Partial<UpdateInfo> = {}): UpdateInfo {
  return {
    current: "1.8.2",
    latest: "1.8.3",
    available: true,
    url: "https://example.com/DOCL_1.8.3_x64-setup.exe",
    portable_url: "https://example.com/DOCL_1.8.3_portable.zip",
    sha256: "installer-hash",
    portable_sha256: "portable-hash",
    notes: "",
    ...overrides,
  };
}

describe("resolveUpdateTarget", () => {
  it("便携版有便携包时选压缩包和对应哈希", () => {
    const target = resolveUpdateTarget(info(), true);
    expect(target.url).toBe("https://example.com/DOCL_1.8.3_portable.zip");
    expect(target.portable).toBe(true);
    expect(target.sha256).toBe("portable-hash");
  });

  it("便携版没有便携包时回退安装包", () => {
    const target = resolveUpdateTarget(info({ portable_url: "" }), true);
    expect(target.url).toBe("https://example.com/DOCL_1.8.3_x64-setup.exe");
    expect(target.portable).toBe(false);
    expect(target.sha256).toBe("installer-hash");
  });

  it("安装版始终使用安装包", () => {
    const target = resolveUpdateTarget(info(), false);
    expect(target.url).toBe("https://example.com/DOCL_1.8.3_x64-setup.exe");
    expect(target.portable).toBe(false);
    expect(target.sha256).toBe("installer-hash");
  });

  it("清单缺少哈希时返回空字符串", () => {
    const target = resolveUpdateTarget(info({ sha256: "" }), false);
    expect(target.sha256).toBe("");
  });
});

describe("update job key", () => {
  it("能区分启动器更新任务与普通下载任务", () => {
    const key = updateJobKey("1.8.3", "https://example.com/a.zip");
    expect(isUpdateJobKey(key)).toBe(true);
    expect(isUpdateJobKey("link:https://example.com/a.zip")).toBe(false);
    expect(isUpdateJobKey(undefined)).toBe(false);
  });
});
