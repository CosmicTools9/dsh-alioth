/**
 * NativeDeviceFrame.tsx — Android/iOS 设计稿设备框（prototype-only）。
 *
 * 只服务离线设计产物：提供设备尺寸、状态栏、安全区与多屏排布，不承载业务控件、
 * 生产导航或跨平台 UI 运行时。生产 Android/iOS MUST 使用 Kotlin/Compose、SwiftUI
 * 原生实现；本文件 MUST NOT 被生产前端导入（门禁：`check-shell-package-consumption.ts`）。
 */
import type { ReactNode } from "react";

export type NativePlatform = "android" | "ios";

export interface NativeDeviceFrameProps {
  platform: NativePlatform;
  /** 屏幕稳定标识，渲染为 `data-native-screen`。 */
  screenId: string;
  title: string;
  subtitle?: string;
  /** 原生屏幕内容（平台中立设计结构，不是 Web Block 嵌入）。 */
  children?: ReactNode;
}

/**
 * Android/iOS 单屏设备框。原型源码按屏组合多个实例形成多屏设计稿；
 * 业务内容经 children 进入安全区，设备框本身不提供导航或业务控件。
 */
export function NativeDeviceFrame({
  platform,
  screenId,
  title,
  subtitle,
  children,
}: NativeDeviceFrameProps) {
  return (
    <figure
      className="native-design-figure"
      data-native-platform={platform}
      data-native-device={platform}
    >
      <div
        className={`native-device native-device-${platform}`}
        data-native-screen={screenId}
      >
        {platform === "ios" ? (
          <div className="native-device-statusbar">
            <span>9:41</span>
            <span className="native-device-island"></span>
            <span>100%</span>
          </div>
        ) : (
          <div className="native-device-statusbar">
            <span>9:41</span>
            <span className="native-device-punch"></span>
            <span>100%</span>
          </div>
        )}
        <div className="native-device-safe-area">
          <div>
            <div className="native-device-title">{title}</div>
            {subtitle ? (
              <div className="native-device-subtitle">{subtitle}</div>
            ) : null}
          </div>
          <div className="native-device-content">{children}</div>
        </div>
        {platform === "ios" ? (
          <div className="native-device-home-indicator"></div>
        ) : (
          <div className="native-device-navbar">
            <span></span>
            <span></span>
            <span></span>
          </div>
        )}
      </div>
      <figcaption className="native-device-caption">{title}</figcaption>
    </figure>
  );
}

export default NativeDeviceFrame;
