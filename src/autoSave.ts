/// 设置页自动保存的序号防竞态逻辑。
/// 每次表单变化推进序号并重建防抖计时器；保存回填前比对序号，
/// 保存途中又有新修改时丢弃旧响应，让下一次防抖保存写入新值。
export interface AutoSaverOptions<T> {
  /// 读取当前应保存的值
  read: () => T;
  /// 提交保存并返回落盘后的值
  save: (value: T) => Promise<T>;
  /// 序号仍是最新时回填界面状态
  apply: (saved: T) => void | Promise<void>;
  /// 取快照前的等待（设置页传 nextTick，让本轮 watcher 先跑完）
  beforeRun?: () => Promise<void>;
  onError?: (error: unknown) => void;
  schedule?: (fn: () => void, delay: number) => number;
  cancel?: (id: number) => void;
  delay?: number;
}

export interface AutoSaver {
  /// 表单发生变化：推进序号并安排防抖保存
  markDirty(): void;
  /// 立即保存（清掉待触发的防抖计时器）
  flush(): Promise<void>;
  /// 立即保存并等待完成
  run(): Promise<void>;
  /// 是否还有尚未落盘的修改
  hasPending(): boolean;
  /// 取消待触发的防抖计时器（卸载时用）
  cancelPending(): void;
}

export function createAutoSaver<T>(options: AutoSaverOptions<T>): AutoSaver {
  const {
    read,
    save,
    apply,
    beforeRun,
    onError,
    schedule = (fn, delay) => setTimeout(fn, delay) as unknown as number,
    cancel = (id) => clearTimeout(id),
    delay = 600,
  } = options;

  let seq = 0;
  let pending = false;
  let timer: number | undefined;

  function clearTimer() {
    if (timer !== undefined) {
      cancel(timer);
      timer = undefined;
    }
  }

  async function run() {
    // 先让本轮表单修改触发的 watcher 跑完，再取快照并生成本次保存的唯一 token；
    // 并发 run（例如防抖保存途中点导入/卸载 flush）时，旧响应不能覆盖新结果
    await beforeRun?.();
    clearTimer();
    pending = false;
    const token = ++seq;
    const snapshot = read();
    try {
      const saved = await save(snapshot);
      // 保存期间又改过设置就放弃回填，让下一次防抖保存继续写入新值
      if (token === seq) await apply(saved);
    } catch (error) {
      if (token === seq) pending = true;
      onError?.(error);
    }
  }

  function markDirty() {
    seq += 1;
    pending = true;
    clearTimer();
    timer = schedule(() => void run(), delay);
  }

  function flush() {
    clearTimer();
    return run();
  }

  return {
    markDirty,
    flush,
    run,
    hasPending: () => pending,
    cancelPending: clearTimer,
  };
}
