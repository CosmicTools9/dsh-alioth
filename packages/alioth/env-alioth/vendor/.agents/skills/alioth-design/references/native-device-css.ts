/** 原生设备框样式（纯字符串，无 React/JSX；供 NativeDeviceFrame 与原型壳共用）。 */
export const NATIVE_DEVICE_CSS_RAW = `
.native-design-stage {
  display: flex;
  flex-wrap: wrap;
  align-items: flex-start;
  gap: 32px;
  padding: 32px;
  min-height: 100vh;
  background: hsl(var(--muted) / 0.35);
}
.native-device {
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: hsl(var(--background));
  color: hsl(var(--foreground));
  border: 10px solid hsl(0 0% 8%);
  box-shadow: 0 24px 60px hsl(0 0% 0% / 0.28);
}
.native-device-android {
  width: 360px;
  height: 760px;
  border-radius: 36px;
}
.native-device-ios {
  width: 390px;
  height: 844px;
  border-radius: 48px;
}
.native-device-statusbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: 28px;
  padding: 0 18px;
  font-size: 11px;
  font-weight: 600;
  color: hsl(var(--foreground) / 0.72);
  flex: none;
}
.native-device-ios .native-device-statusbar {
  padding-top: 8px;
  height: 44px;
}
.native-device-island {
  width: 84px;
  height: 22px;
  border-radius: 999px;
  background: hsl(0 0% 6%);
  margin: 0 auto;
}
.native-device-punch {
  width: 10px;
  height: 10px;
  border-radius: 999px;
  background: hsl(0 0% 6%);
  margin-left: 8px;
}
.native-device-safe-area {
  display: flex;
  flex: 1;
  min-height: 0;
  flex-direction: column;
  gap: 16px;
  padding: 12px 18px;
}
.native-device-title {
  font-size: 22px;
  font-weight: 700;
  line-height: 1.25;
}
.native-device-subtitle {
  font-size: 12px;
  color: hsl(var(--muted-foreground));
}
.native-device-content {
  flex: 1;
  min-height: 0;
  overflow: auto;
  border-radius: 16px;
  background: hsl(var(--card));
  border: 1px solid hsl(var(--border));
  padding: 16px;
  font-size: 13px;
  color: hsl(var(--muted-foreground));
}
.native-device-navbar {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 48px;
  height: 40px;
  flex: none;
  border-top: 1px solid hsl(var(--border));
}
.native-device-navbar span {
  width: 16px;
  height: 16px;
  border: 2px solid hsl(var(--muted-foreground) / 0.65);
}
.native-device-navbar span:nth-child(1) { border-radius: 4px; }
.native-device-navbar span:nth-child(2) { border-radius: 999px; }
.native-device-navbar span:nth-child(3) { border-radius: 0 0 4px 4px; }
.native-device-home-indicator {
  width: 132px;
  height: 5px;
  margin: 8px auto 10px;
  border-radius: 999px;
  background: hsl(var(--foreground) / 0.55);
  flex: none;
}
.native-device-caption {
  margin-top: 10px;
  font-size: 12px;
  color: hsl(var(--muted-foreground));
  text-align: center;
}
.native-design-stage figure { margin: 0; }
`;
