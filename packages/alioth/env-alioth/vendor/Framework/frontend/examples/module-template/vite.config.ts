import { defineModuleViteConfig } from '@alioth/config/vite';

// 模块 vite 配置唯一形态 = defineModuleViteConfig 工厂（externals / 单副本锚 / CSS 子路径映射
// 全在工厂内单源维护）。本模板曾自持 47 行手写 config（externals 清单手抄 ⇒ 与工厂漂移，
// 2026-10-11 双线排查实证），现回归工厂——新模块照抄本文件即可，MUST NOT 手写 externals。
export default defineModuleViteConfig({
  rootDir: import.meta.dirname,
  moduleName: 'template',
  port: 5200,
});
