/**
 * gateway-shell.shim.mjs — 原型构建的共享壳外置垫片(候选 2「烘焙」收敛,2026-10-12 试点)。
 *
 * 模块原型源码以固定裸标识符 `alioth-prototype-shell` 导入共享壳(布局无关,esbuild
 * --alias 解析到本文件);本垫片在运行时从全局 AliothGatewayShell(gateway-shell.bundle.js
 * IIFE,由 html 在 bundle 之前注入)读取导出——壳修复只需重出共享 bundle,全部原型
 * 即时生效,不再随每份 m-v*.bundle.js 冻结烘焙。
 * 导出面与 gateway-shell.tsx 逐名对应(类型名运行时为 undefined,esbuild 按值用途裁剪)。
 */
const S = globalThis.AliothGatewayShell;
if (!S) throw new Error('共享壳未加载:html 须在 bundle 前注入 vendor/gateway-shell.bundle.js(AliothGatewayShell)');
const n = (k) => S[k];
export const registerModuleAccent = n('registerModuleAccent');
export const moduleAccentStyleFor = n('moduleAccentStyleFor');
export const MENU_MODES = n('MENU_MODES');
export const ModuleTabs = n('ModuleTabs');
export const Breadcrumbs = n('Breadcrumbs');
export const SearchSlot = n('SearchSlot');
export const ActionGroup = n('ActionGroup');
export const UserMenu = n('UserMenu');
export const TopBar = n('TopBar');
export const Footer = n('Footer');
export const WorkspaceDock = n('WorkspaceDock');
export const MainNav = n('MainNav');
export const NavDrawer = n('NavDrawer');
export const SidebarFoot = n('SidebarFoot');
export const NavPills = n('NavPills');
export const IconRail = n('IconRail');
export const SecondaryNavColumn = n('SecondaryNavColumn');
export const MenuModeSwatch = n('MenuModeSwatch');
export const MenuModePicker = n('MenuModePicker');
export const GatewayShell = n('GatewayShell');
export const Navigation = n('Navigation');
export default S.GatewayShell;
