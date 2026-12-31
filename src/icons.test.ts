import { describe, expect, it } from "vitest";
import { ICONS } from "./icons";

describe("icon registry", () => {
  it("所有图标都有非空 path", () => {
    for (const [name, paths] of Object.entries(ICONS)) {
      expect(paths.length, name).toBeGreaterThan(0);
      for (const d of paths) {
        expect(d.trim().length, name).toBeGreaterThan(0);
        expect(d, name).toMatch(/^[Mm]/);
      }
    }
  });

  it("高频语义图标都已提供", () => {
    for (const name of [
      "download",
      "install",
      "update",
      "export",
      "import",
      "save",
      "error",
      "warning",
      "info",
      "success",
      "help",
      "folder-open",
      "world",
      "screenshot",
      "mod",
      "resourcepack",
      "shader",
      "server",
      "tunnel",
      "qr-code",
      "cloud",
      "terminal",
      "translate",
      "palette",
      "shield",
      "key",
      "hard-drive",
      "cpu",
      "memory",
      "filter",
      "more",
      "pause",
    ]) {
      expect(ICONS, name).toHaveProperty(name);
    }
  });
});
