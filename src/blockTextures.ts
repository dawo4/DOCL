import { api, type BlockTexture } from "./api";

/// 方块贴图在前端按「实例 + 方块名」缓存，3D 预览与材料清单共用同一份数据
const cache = new Map<string, BlockTexture>();
const inflight = new Map<string, Promise<void>>();

function keyOf(instanceId: string, name: string) {
  return `${instanceId}\u0000${name}`;
}

export function cachedBlockTexture(
  instanceId: string,
  name: string
): BlockTexture | undefined {
  return cache.get(keyOf(instanceId, name));
}

export async function loadBlockTextures(instanceId: string, names: string[]) {
  const unique = [...new Set(names.map((name) => name.trim()).filter(Boolean))];
  const waits: Promise<void>[] = [];
  const need: string[] = [];
  for (const name of unique) {
    const key = keyOf(instanceId, name);
    if (cache.has(key)) continue;
    const pending = inflight.get(key);
    if (pending) {
      waits.push(pending);
    } else {
      need.push(name);
    }
  }
  // 后端单次最多处理 600 个；一批发过去只打开一次 jar 索引
  for (let index = 0; index < need.length; index += 600) {
    const chunk = need.slice(index, index + 600);
    const task = api
      .schematicsTextures(instanceId, chunk)
      .then((list) => {
        for (const item of list) {
          cache.set(keyOf(instanceId, item.name), item);
        }
      })
      .catch(() => {
        // 读取贴图失败不阻塞预览，前端会回退到纯色方块
      })
      .finally(() => {
        for (const name of chunk) inflight.delete(keyOf(instanceId, name));
      });
    for (const name of chunk) inflight.set(keyOf(instanceId, name), task);
    waits.push(task);
  }
  if (waits.length) await Promise.all(waits);
}

export function blockTextureMap(instanceId: string, names: string[]) {
  const map: Record<string, BlockTexture> = {};
  for (const name of names) {
    const item = cache.get(keyOf(instanceId, name));
    if (item) map[name] = item;
  }
  return map;
}
