import { Alert, CloseButton } from "@heroui/react";
import type { KanamiApi } from "../useKanami";

/// 常驻错误横幅：必须手动关闭，避免用户切页回来就看不到出了什么事。
export default function ErrorBanner({ k }: { k: KanamiApi }) {
  if (!k.error) return null;
  return (
    <Alert className="mb-4" status="warning">
      <Alert.Indicator />
      <Alert.Content>
        <Alert.Title>{k.error}</Alert.Title>
      </Alert.Content>
      <CloseButton aria-label="关闭" onPress={k.clearError} />
    </Alert>
  );
}
