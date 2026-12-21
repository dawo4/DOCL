import { createApp } from "vue";
import App from "./App.vue";
import { openExternal } from "./api";
import "./styles/theme.css";

// 兜底拦截：任何遗漏的外部链接都不允许 WebView 内部跳转，一律交给系统浏览器，
// 避免启动器界面被替换成网页后没有返回入口。
function interceptExternalAnchor(event: MouseEvent) {
  if (event.defaultPrevented) return;
  const target = event.target;
  if (!(target instanceof Element)) return;
  const anchor = target.closest("a[href]");
  if (!anchor) return;
  const href = (anchor.getAttribute("href") ?? "").trim();
  if (!/^(https?:\/\/|mailto:)/i.test(href)) return;
  event.preventDefault();
  void openExternal(href);
}

document.addEventListener("click", interceptExternalAnchor);
document.addEventListener("auxclick", interceptExternalAnchor);

createApp(App).mount("#app");
