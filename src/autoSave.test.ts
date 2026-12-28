import { describe, expect, it } from "vitest";
import { createAutoSaver } from "./autoSave";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("createAutoSaver", () => {
  it("保存途中再次修改时，旧响应不会回填覆盖新值", async () => {
    const saves: Array<{ value: string; d: ReturnType<typeof deferred<string>> }> = [];
    const applied: string[] = [];
    const saver = createAutoSaver<string>({
      delay: 0,
      schedule: () => 1,
      cancel: () => {},
      read: () => `v${saves.length + 1}`,
      save: (value) => {
        const d = deferred<string>();
        saves.push({ value, d });
        return d.promise;
      },
      apply: (saved) => {
        applied.push(saved);
      },
    });

    saver.markDirty();
    const first = saver.run();
    // run 内部会先 await 一次 nextTick 钩子，等微任务跑完才真正进入 save
    await Promise.resolve();
    expect(saves.map((item) => item.value)).toEqual(["v1"]);

    // 保存尚未返回，用户又改了设置
    saver.markDirty();
    saves[0].d.resolve("saved-v1");
    await first;
    expect(applied).toEqual([]);

    const second = saver.run();
    await Promise.resolve();
    expect(saves.map((item) => item.value)).toEqual(["v1", "v2"]);
    saves[1].d.resolve("saved-v2");
    await second;
    expect(applied).toEqual(["saved-v2"]);
  });

  it("同一 tick 内先 flush 再触发 watcher：序号在 nextTick 后捕获，回填不会被丢弃", async () => {
    const applied: string[] = [];
    let ticks = 0;
    const saver = createAutoSaver<string>({
      delay: 0,
      schedule: () => 1,
      cancel: () => {},
      // 模拟组件里的 await nextTick()：flush 时 watcher 才开始跑并递增序号
      beforeRun: async () => {
        if (ticks === 0) saver.markDirty();
        ticks += 1;
      },
      read: () => "value",
      save: async (value) => `${value}-saved`,
      apply: (saved) => {
        applied.push(saved);
      },
    });

    await saver.flush();
    expect(applied).toEqual(["value-saved"]);
    expect(saver.hasPending()).toBe(false);
  });

  it("保存失败走 onError，不调用回填", async () => {
    const errors: unknown[] = [];
    const applied: string[] = [];
    const saver = createAutoSaver<string>({
      delay: 0,
      schedule: () => 1,
      cancel: () => {},
      read: () => "value",
      save: async () => {
        throw new Error("保存失败");
      },
      apply: (saved) => {
        applied.push(saved);
      },
      onError: (error) => {
        errors.push(error);
      },
    });

    await saver.run();
    expect(applied).toEqual([]);
    expect(errors).toHaveLength(1);
    expect(String(errors[0])).toContain("保存失败");
  });
});
