import { api } from "./api";

/// 同一张图片在前端只触发一次后端代理请求；后端另有磁盘缓存
const pending = new Map<string, Promise<string>>();
/// 避免一次会话浏览大量项目后把 data URL 全留在内存里
const MAX_ENTRIES = 80;

export function loadProxiedImage(url: string): Promise<string> {
  const key = url.trim();
  if (!/^https?:\/\//i.test(key)) {
    return Promise.reject(new Error("图片地址无效"));
  }
  const cached = pending.get(key);
  if (cached) return cached;
  const request = api.imageProxy(key).catch((error) => {
    pending.delete(key);
    throw error;
  });
  if (pending.size >= MAX_ENTRIES) {
    const oldest = pending.keys().next().value;
    if (oldest) pending.delete(oldest);
  }
  pending.set(key, request);
  return request;
}
