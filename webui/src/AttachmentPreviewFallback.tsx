import { Flex, Modal, Spin } from 'antd';

/**
 * Lightweight loading shell shown immediately while a lazy attachment preview
 * chunk (image viewer or full document viewer) is being fetched. Kept in its
 * own module so `AttachmentPreviewEntry` stays a pure dynamic import target.
 */
export function AttachmentPreviewFallback() {
  return (
    <Modal
      open
      centered
      footer={null}
      closable={false}
      maskClosable={false}
      width={300}
    >
      <Flex align="center" justify="center" gap={10} style={{ padding: '20px 0' }}>
        <Spin />
        <span>正在加载预览…</span>
      </Flex>
    </Modal>
  );
}
