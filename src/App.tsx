import { useFormFactor } from "./usePlatform";
import { useKanami } from "./useKanami";
import DesktopApp from "./desktop/DesktopApp";
import MobileApp from "./mobile/MobileApp";
import { Toast } from "@heroui/react";

/// 应用根组件。
///
/// 桌面与移动都用 HeroUI —— 两套外壳共享同一个 useKanami 状态和同一组面板，
/// 业务逻辑一份，只在导航布局上分叉。
export default function App() {
  const factor = useFormFactor();
  const kanami = useKanami();

  return (
    <>
      {factor === "mobile" ? <MobileApp k={kanami} /> : <DesktopApp k={kanami} />}
      <Toast.Provider placement="bottom" />
    </>
  );
}
