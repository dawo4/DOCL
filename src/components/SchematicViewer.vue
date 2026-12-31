<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import type {
  InstancedMesh,
  Material,
  PerspectiveCamera,
  Scene,
  Texture,
  WebGLRenderer,
} from "three";
import type { BlockTexture, SchematicScene } from "../api";
import WoodButton from "./WoodButton.vue";
import WoodSlider from "./WoodSlider.vue";
import WoodToggle from "./WoodToggle.vue";

const props = defineProps<{
  data: SchematicScene;
  textures: Record<string, BlockTexture>;
}>();
const emit = defineEmits<{ (e: "shown", value: number): void }>();

const host = ref<HTMLElement | null>(null);
const canvas = ref<HTMLCanvasElement | null>(null);
const loading = ref(true);
const error = ref("");
const layer = ref(Math.max(1, props.data.height || 1));
const layerOnly = ref(false);
const zoom = ref(1);
const zoomPercent = computed(() => Math.round(zoom.value * 100));
const totalHeight = computed(() => Math.max(1, props.data.height || 1));

type Three = typeof import("three");
let three: Three | null = null;
let renderer: WebGLRenderer | null = null;
let scene: Scene | null = null;
let camera: PerspectiveCamera | null = null;
let geometry: import("three").BoxGeometry | null = null;
let crossGeometry: import("three").BufferGeometry | null = null;

interface MeshEntry {
  mesh: InstancedMesh;
  indices: Int32Array;
  materials: Material[];
  textures: Texture[];
}

let meshEntries: MeshEntry[] = [];
let xs = new Float32Array();
let ys = new Float32Array();
let zs = new Float32Array();
let yGrid = new Int16Array();

let width = 1;
let height = 1;
let length = 1;
let radius = 1;
let baseDistance = 8;
let yaw = Math.PI / 4;
let pitch = 0.58;
let drag: { pointerId: number; x: number; y: number; yaw: number; pitch: number } | null = null;
let resizeObserver: ResizeObserver | null = null;
let disposed = false;
let buildToken = 0;

function disposeMeshEntries() {
  for (const entry of meshEntries) {
    scene?.remove(entry.mesh);
    entry.mesh.dispose();
    for (const material of entry.materials) material.dispose();
    for (const texture of entry.textures) texture.dispose();
  }
  meshEntries = [];
  geometry?.dispose();
  geometry = null;
  crossGeometry?.dispose();
  crossGeometry = null;
}

/// 火把、植物、栏杆这类透明贴图方块用两片交叉平面渲染，避免立方体六面出现碎片
function createCrossGeometry(mod: Three) {
  const geometry = new mod.BufferGeometry();
  const positions = new Float32Array([
    -0.5, -0.5, 0, 0.5, -0.5, 0, 0.5, 0.5, 0, -0.5, 0.5, 0,
    0, -0.5, -0.5, 0, -0.5, 0.5, 0, 0.5, 0.5, 0, 0.5, -0.5,
  ]);
  const uvs = new Float32Array([
    0, 0, 1, 0, 1, 1, 0, 1,
    0, 0, 1, 0, 1, 1, 0, 1,
  ]);
  const normals = new Float32Array([
    0, 0, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1,
    1, 0, 0, 1, 0, 0, 1, 0, 0, 1, 0, 0,
  ]);
  geometry.setAttribute("position", new mod.BufferAttribute(positions, 3));
  geometry.setAttribute("uv", new mod.BufferAttribute(uvs, 2));
  geometry.setAttribute("normal", new mod.BufferAttribute(normals, 3));
  geometry.setIndex([0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);
  return geometry;
}

function render() {
  if (!renderer || !scene || !camera) return;
  renderer.render(scene, camera);
}

function updateCamera() {
  if (!camera) return;
  const hostWidth = Math.max(host.value?.clientWidth ?? 640, 1);
  const hostHeight = Math.max(host.value?.clientHeight ?? 420, 1);
  camera.aspect = hostWidth / hostHeight;
  const distance = baseDistance / Math.max(zoom.value, 0.2);
  const cosPitch = Math.cos(pitch);
  camera.position.set(
    distance * cosPitch * Math.sin(yaw),
    distance * Math.sin(pitch),
    distance * cosPitch * Math.cos(yaw)
  );
  camera.lookAt(0, 0, 0);
  camera.near = Math.max(0.05, distance / 100);
  camera.far = distance * 8 + radius * 8;
  camera.updateProjectionMatrix();
}

function applyLayer() {
  if (!three || !meshEntries.length) {
    emit("shown", 0);
    return;
  }
  const maxLayer = Math.max(1, Math.min(layer.value, totalHeight.value));
  const maxY = maxLayer - 1;
  const single = layerOnly.value;
  const matrix = new three.Matrix4();
  let shown = 0;
  for (const entry of meshEntries) {
    let count = 0;
    for (let index = 0; index < entry.indices.length; index += 1) {
      const blockIndex = entry.indices[index];
      const gy = yGrid[blockIndex];
      if (single ? gy !== maxY : gy > maxY) continue;
      matrix.makeTranslation(xs[blockIndex], ys[blockIndex], zs[blockIndex]);
      entry.mesh.setMatrixAt(count, matrix);
      count += 1;
    }
    entry.mesh.count = count;
    entry.mesh.instanceMatrix.needsUpdate = true;
    shown += count;
  }
  emit("shown", shown);
  render();
}

async function buildScene() {
  const mod = three;
  if (!mod || !scene) return;
  const token = ++buildToken;
  disposeMeshEntries();
  const data = props.data;
  const textureMap = props.textures;
  const count = data.blocks.length;
  xs = new Float32Array(count);
  ys = new Float32Array(count);
  zs = new Float32Array(count);
  yGrid = new Int16Array(count);
  width = Math.max(data.width || 1, 1);
  height = Math.max(data.height || 1, 1);
  length = Math.max(data.length || 1, 1);
  const paletteCount = Math.max(data.palette.length, 1);
  const perPalette: number[][] = Array.from({ length: paletteCount }, () => []);
  for (let index = 0; index < count; index += 1) {
    const packed = data.blocks[index];
    const gx = packed % 4096;
    const gy = Math.floor(packed / 4096) % 4096;
    const gz = Math.floor(packed / 16777216) % 4096;
    const palette = Math.floor(packed / 68719476736) % 65536;
    xs[index] = gx - width / 2 + 0.5;
    ys[index] = gy - height / 2 + 0.5;
    zs[index] = gz - length / 2 + 0.5;
    yGrid[index] = gy;
    if (palette < perPalette.length) perPalette[palette].push(index);
  }
  radius = Math.max(2, Math.hypot(width, height, length) / 2);
  baseDistance = (radius / Math.sin((42 * Math.PI) / 360)) * 1.08;

  const entries = perPalette
    .map((indices, palette) => ({ indices, palette }))
    .filter((entry) => entry.indices.length > 0);
  const loader = new mod.TextureLoader();
  const textureCache = new Map<string, Promise<Texture | null>>();
  const loadTexture = (url?: string | null) => {
    if (!url) return Promise.resolve(null);
    const cached = textureCache.get(url);
    if (cached) return cached;
    const request = loader
      .loadAsync(url)
      .then((texture) => {
        texture.magFilter = mod.NearestFilter;
        texture.minFilter = mod.NearestFilter;
        texture.generateMipmaps = false;
        texture.colorSpace = mod.SRGBColorSpace;
        texture.wrapS = mod.ClampToEdgeWrapping;
        texture.wrapT = mod.ClampToEdgeWrapping;
        return texture;
      })
      .catch(() => null);
    textureCache.set(url, request);
    return request;
  };
  const loaded = await Promise.all(
    entries.map(async (entry) => {
      const name = data.palette_names?.[entry.palette] ?? "";
      const blockTexture =
        textureMap[name] ??
        textureMap[name.replace(/^minecraft:/, "")] ??
        textureMap[`minecraft:${name}`];
      const [top, side, bottom] = await Promise.all([
        loadTexture(blockTexture?.top),
        loadTexture(blockTexture?.side),
        loadTexture(blockTexture?.bottom),
      ]);
      return { ...entry, top, side, bottom, cross: Boolean(blockTexture?.cross) };
    })
  );
  if (token !== buildToken || disposed) {
    for (const item of loaded) {
      for (const texture of [item.top, item.side, item.bottom]) texture?.dispose();
    }
    return;
  }
  const box = new mod.BoxGeometry(1, 1, 1);
  geometry = box;
  const cross = createCrossGeometry(mod);
  crossGeometry = cross;
  for (const item of loaded) {
    const color = new mod.Color(data.palette[item.palette] || "#9aa0a6");
    const materials = new Set<Material>();
    const textures = new Set<Texture>();
    const makeMaterial = (map: Texture | null, doubleSided = false) => {
      const material = map
        ? new mod.MeshLambertMaterial({
            map,
            alphaTest: 0.5,
            side: doubleSided ? mod.DoubleSide : mod.FrontSide,
          })
        : new mod.MeshLambertMaterial({
            color,
            side: doubleSided ? mod.DoubleSide : mod.FrontSide,
          });
      materials.add(material);
      if (map) textures.add(map);
      return material;
    };
    let mesh: InstancedMesh;
    if (item.cross) {
      const sprite = item.side ?? item.top;
      const material = makeMaterial(sprite, true);
      mesh = new mod.InstancedMesh(
        cross,
        material,
        Math.max(item.indices.length, 1)
      );
    } else {
      const sideMat = makeMaterial(item.side ?? item.top);
      const topMat = makeMaterial(item.top);
      const bottomMat = makeMaterial(item.bottom ?? item.top ?? item.side);
      const faceMaterials = [sideMat, sideMat, topMat, bottomMat, sideMat, sideMat];
      mesh = new mod.InstancedMesh(
        box,
        faceMaterials,
        Math.max(item.indices.length, 1)
      );
    }
    mesh.frustumCulled = false;
    mesh.instanceMatrix.setUsage(mod.DynamicDrawUsage);
    scene.add(mesh);
    meshEntries.push({
      mesh,
      indices: Int32Array.from(item.indices),
      materials: [...materials],
      textures: [...textures],
    });
  }
  applyLayer();
}

function resize() {
  if (!renderer || !host.value || !camera) return;
  const width = Math.max(host.value.clientWidth, 1);
  const height = Math.max(host.value.clientHeight, 1);
  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
  renderer.setSize(width, height, false);
  updateCamera();
  render();
}

function rotateLeft() {
  yaw += Math.PI / 12;
  updateCamera();
  render();
}

function rotateRight() {
  yaw -= Math.PI / 12;
  updateCamera();
  render();
}

function resetView() {
  yaw = Math.PI / 4;
  pitch = 0.58;
  zoom.value = 1;
  updateCamera();
  render();
}

function onPointerDown(event: PointerEvent) {
  if (event.button !== 0 && event.button !== 2) return;
  const target = event.currentTarget as HTMLCanvasElement;
  target.setPointerCapture(event.pointerId);
  drag = {
    pointerId: event.pointerId,
    x: event.clientX,
    y: event.clientY,
    yaw,
    pitch,
  };
  event.preventDefault();
}

function onPointerMove(event: PointerEvent) {
  if (!drag || event.pointerId !== drag.pointerId) return;
  const dx = event.clientX - drag.x;
  const dy = event.clientY - drag.y;
  // 往左拖模型向左转，跟随指针方向；右键拖动同样生效
  yaw = drag.yaw - dx * 0.008;
  pitch = Math.min(1.45, Math.max(0.08, drag.pitch - dy * 0.006));
  updateCamera();
  render();
}

function onPointerUp(event: PointerEvent) {
  if (!drag || event.pointerId !== drag.pointerId) return;
  drag = null;
  const target = event.currentTarget as HTMLCanvasElement;
  if (target.hasPointerCapture(event.pointerId)) {
    target.releasePointerCapture(event.pointerId);
  }
}

function onWheel(event: WheelEvent) {
  event.preventDefault();
  const factor = event.deltaY > 0 ? 0.9 : 1.1;
  zoom.value = Math.min(3.5, Math.max(0.4, zoom.value * factor));
  updateCamera();
  render();
}

async function init() {
  if (!canvas.value || !host.value) return;
  loading.value = true;
  error.value = "";
  try {
    const mod = await import("three");
    if (disposed) return;
    three = mod;
    renderer = new mod.WebGLRenderer({
      canvas: canvas.value,
      antialias: true,
      alpha: true,
    });
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.outputColorSpace = mod.SRGBColorSpace;
    renderer.setClearColor(0x000000, 0);
    scene = new mod.Scene();
    camera = new mod.PerspectiveCamera(42, 1, 0.05, 5000);
    scene.add(new mod.HemisphereLight(0xffffff, 0x77736c, 2.2));
    const keyLight = new mod.DirectionalLight(0xffffff, 1.6);
    keyLight.position.set(1.5, 2.5, 2);
    scene.add(keyLight);
    const fillLight = new mod.DirectionalLight(0xffffff, 0.55);
    fillLight.position.set(-1.5, 1.2, -1.5);
    scene.add(fillLight);
    await buildScene();
    if (disposed) return;
    resizeObserver = new ResizeObserver(() => resize());
    resizeObserver.observe(host.value);
    resize();
  } catch (err) {
    error.value = `3D 预览初始化失败：${String(err)}`;
  } finally {
    loading.value = false;
  }
}

watch(
  () => [props.data, props.textures],
  async () => {
    layer.value = Math.max(1, props.data.height || 1);
    layerOnly.value = false;
    if (!three) return;
    await buildScene();
    resize();
  }
);

watch([layer, layerOnly], () => {
  applyLayer();
});

onMounted(() => {
  void init();
});

onBeforeUnmount(() => {
  disposed = true;
  buildToken += 1;
  resizeObserver?.disconnect();
  resizeObserver = null;
  disposeMeshEntries();
  renderer?.dispose();
  renderer?.forceContextLoss();
  renderer = null;
  scene = null;
  camera = null;
  three = null;
});
</script>

<template>
  <div class="viewer3d">
    <div class="viewer3d__stage">
      <div ref="host" class="viewer3d__host">
        <canvas
          ref="canvas"
          class="viewer3d__canvas"
          @pointerdown="onPointerDown"
          @pointermove="onPointerMove"
          @pointerup="onPointerUp"
          @pointercancel="onPointerUp"
          @wheel="onWheel"
          @contextmenu.prevent
        />
        <div v-if="loading" class="viewer3d__overlay">正在加载贴图…</div>
        <div v-else-if="error" class="viewer3d__overlay viewer3d__overlay--error">
          {{ error }}
        </div>
      </div>
      <p class="viewer3d__tip muted small">左键 / 右键拖动旋转 · 滚轮缩放</p>
    </div>
    <aside class="viewer3d__side">
      <div class="viewer3d__group">
        <div class="viewer3d__group-title">视角</div>
        <div class="viewer3d__row">
          <WoodButton variant="soft" size="sm" block @click="rotateLeft">左转</WoodButton>
          <WoodButton variant="soft" size="sm" block @click="rotateRight">右转</WoodButton>
        </div>
        <WoodButton variant="ghost" size="sm" block @click="resetView">重置视角</WoodButton>
      </div>
      <div class="viewer3d__group">
        <div class="viewer3d__group-head">
          <span class="viewer3d__group-title">缩放</span>
          <span class="viewer3d__value mono">{{ zoomPercent }}%</span>
        </div>
        <WoodSlider v-model="zoom" :min="0.4" :max="3.5" :step="0.05" />
      </div>
      <div class="viewer3d__group">
        <div class="viewer3d__group-head">
          <span class="viewer3d__group-title">逐层预览</span>
          <span class="viewer3d__value mono">{{ layer }} / {{ totalHeight }} 层</span>
        </div>
        <div class="viewer3d__layer-row">
          <WoodButton
            variant="ghost"
            size="sm"
            :disabled="layer <= 1"
            @click="layer = Math.max(1, layer - 1)"
          >
            −
          </WoodButton>
          <WoodSlider v-model="layer" :min="1" :max="totalHeight" :step="1" />
          <WoodButton
            variant="ghost"
            size="sm"
            :disabled="layer >= totalHeight"
            @click="layer = Math.min(totalHeight, layer + 1)"
          >
            +
          </WoodButton>
        </div>
        <label class="viewer3d__toggle-row">
          <span>只看当前层</span>
          <WoodToggle v-model="layerOnly" />
        </label>
      </div>
    </aside>
  </div>
</template>

<style scoped>
/* 主区留给 3D 预览，控制项全部收进右侧设置栏；沿用启动器的 2px 直角 + 浮雕边框 */
.viewer3d {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 212px;
  align-items: stretch;
  gap: 10px;
}

.viewer3d__stage {
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-width: 0;
}

.viewer3d__host {
  position: relative;
  height: clamp(320px, 50vh, 460px);
  border: var(--edge-card);
  border-top-color: var(--edge-card-t);
  border-left-color: var(--edge-card-l);
  border-right-color: var(--edge-card-r);
  border-bottom-color: var(--edge-card-b);
  border-radius: 2px;
  background: var(--panel-2);
  box-shadow: var(--shadow-card);
  overflow: hidden;
}

.viewer3d__canvas {
  display: block;
  width: 100%;
  height: 100%;
  cursor: grab;
  touch-action: none;
}

.viewer3d__canvas:active {
  cursor: grabbing;
}

.viewer3d__overlay {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--muted);
  font-size: var(--text-sm);
  pointer-events: none;
  background: color-mix(in srgb, var(--panel) 82%, transparent);
}

.viewer3d__overlay--error {
  color: var(--danger);
  padding: 16px;
  text-align: center;
  background: var(--panel);
}

.viewer3d__tip {
  margin: 0;
}

.viewer3d__side {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 10px;
  border: var(--edge-card);
  border-top-color: var(--edge-card-t);
  border-left-color: var(--edge-card-l);
  border-right-color: var(--edge-card-r);
  border-bottom-color: var(--edge-card-b);
  border-radius: 2px;
  background: var(--panel-2);
  box-shadow: var(--shadow-card);
}

.viewer3d__group {
  display: flex;
  flex-direction: column;
  gap: 7px;
  padding-bottom: 10px;
  border-bottom: 1px dashed var(--line);
}

.viewer3d__group:last-child {
  padding-bottom: 0;
  border-bottom: none;
}

.viewer3d__group-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px;
}

.viewer3d__group-title {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--walnut-deep);
  font-size: var(--text-sm);
  font-weight: 800;
  letter-spacing: 0.01em;
}

/* 和全局小节标题一致的像素方点 */
.viewer3d__group-title::before {
  content: "";
  width: 6px;
  height: 6px;
  flex-shrink: 0;
  background: var(--moss);
  box-shadow:
    -1px 0 0 color-mix(in srgb, var(--moss) 52%, #fff),
    0 -1px 0 color-mix(in srgb, var(--moss) 52%, #fff),
    1px 0 0 color-mix(in srgb, var(--moss) 58%, #000),
    0 1px 0 color-mix(in srgb, var(--moss) 58%, #000);
}

.viewer3d__value {
  color: var(--ink-soft);
  font-size: var(--text-sm);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.viewer3d__row {
  display: flex;
  gap: 6px;
}

.viewer3d__layer-row {
  display: flex;
  align-items: center;
  gap: 6px;
}

.viewer3d__layer-row :deep(.slider) {
  flex: 1;
  min-width: 0;
}

.viewer3d__toggle-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  color: var(--ink-soft);
  font-size: var(--text-sm);
  cursor: pointer;
  user-select: none;
}
</style>
