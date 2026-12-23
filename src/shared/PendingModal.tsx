import { Button, Modal } from "@heroui/react";
import { Check, X } from "lucide-react";
import type { KanamiApi } from "../useKanami";
import { S } from "../strings";

/// 接入确认弹窗：首次接入需音源端点一次「允许」，之后记住该设备。
export default function PendingModal({ k }: { k: KanamiApi }) {
  const open = k.pending.length > 0;

  return (
    <Modal.Backdrop
      isDismissable={false}
      isKeyboardDismissDisabled
      isOpen={open}
    >
      <Modal.Container>
        <Modal.Dialog className="sm:max-w-[420px]">
          <Modal.Header>
            <Modal.Heading>{S.pendingTitle}</Modal.Heading>
          </Modal.Header>
          <Modal.Body className="flex flex-col gap-3">
            <p className="text-sm text-muted">{S.pendingHint}</p>
            {k.pending.map((req) => (
              <div
                key={req.device_id}
                className="flex items-center justify-between gap-3 rounded-xl border border-border p-3"
              >
                <div className="min-w-0">
                  <div className="truncate font-medium">{req.name}</div>
                  <div className="truncate text-xs text-muted">{req.addr}</div>
                </div>
                <div className="flex shrink-0 gap-2">
                  <Button size="sm" onPress={() => void k.approvePeer(req.device_id)}>
                    <Check className="size-4" />
                    {S.pendingApprove}
                  </Button>
                  <Button
                    size="sm"
                    variant="danger-soft"
                    onPress={() => void k.rejectPeer(req.device_id)}
                  >
                    <X className="size-4" />
                    {S.pendingReject}
                  </Button>
                </div>
              </div>
            ))}
          </Modal.Body>
        </Modal.Dialog>
      </Modal.Container>
    </Modal.Backdrop>
  );
}
