import { forwardRef, memo, useImperativeHandle, useLayoutEffect, useRef } from 'react';
import type { ComponentProps, CSSProperties, RefObject, UIEvent } from 'react';
import { Bubble } from '@ant-design/x';
import type { BubbleItemType, BubbleListProps } from '@ant-design/x';
import { useVirtualizer } from '@tanstack/react-virtual';

const MemoBubble = memo(Bubble);

type BubbleComponentProps = ComponentProps<typeof Bubble>;

export interface VirtualBubbleListHandle {
  scrollToKey: (
    key: string,
    options?: {
      align?: 'start' | 'center' | 'end';
      behavior?: ScrollBehavior;
    },
  ) => boolean;
}

interface VirtualBubbleListProps {
  items: BubbleItemType[];
  role: BubbleListProps['role'];
  scrollRef: RefObject<HTMLDivElement | null>;
  stickToBottomRef: RefObject<boolean>;
  onScroll?: (event: UIEvent<HTMLDivElement>) => void;
}

function estimateItemSize(item: BubbleItemType | undefined): number {
  if (!item) return 96;
  if (item.role === 'history') return 48;
  if (item.role === 'user') return 92;
  if (item.role === 'system') return 84;
  return 148;
}

function resolveBubbleProps(
  item: BubbleItemType,
  role: BubbleListProps['role'],
): BubbleComponentProps {
  const cfg = item.role && role ? role[item.role] : undefined;
  const merged = {
    ...(typeof cfg === 'function' ? cfg(item) : cfg),
    ...item,
  } as Record<string, unknown>;
  const {
    key: _key,
    role: itemRole,
    status: _status,
    extraInfo: _extraInfo,
    classNames: rawClassNames,
    styles: rawStyles,
    ...rest
  } = merged;
  const classNames = (rawClassNames ?? {}) as Record<string, string | undefined>;
  const styles = (rawStyles ?? {}) as Record<string, CSSProperties | undefined>;
  const {
    root: rootClassName,
    bubble: bubbleClassName,
    ...otherClassNames
  } = classNames;
  const { root: rootStyle, bubble: bubbleStyle, ...otherStyles } = styles;
  const itemClassName = rootClassName ?? bubbleClassName;
  const className =
    [itemRole === 'system' ? 'ant-bubble-system' : undefined, itemClassName]
      .filter(Boolean)
      .join(' ') || undefined;
  const props = {
    ...rest,
    className,
    classNames: otherClassNames,
    styles: otherStyles,
    style: rootStyle ?? bubbleStyle,
  } as BubbleComponentProps;
  return props;
}

const BubbleRow = memo(function BubbleRow({
  item,
  role,
}: {
  item: BubbleItemType;
  role: BubbleListProps['role'];
}) {
  return <MemoBubble {...resolveBubbleProps(item, role)} />;
});

const VirtualBubbleList = forwardRef<VirtualBubbleListHandle, VirtualBubbleListProps>(
  function VirtualBubbleList({ items, role, scrollRef, stickToBottomRef, onScroll }, ref) {
    const itemsRef = useRef(items);
    itemsRef.current = items;
    // oxlint-disable-next-line react/incompatible-library -- TanStack Virtual owns its mutable instance.
    const virtualizer = useVirtualizer({
      count: items.length,
      getScrollElement: () => scrollRef.current,
      estimateSize: (index) => estimateItemSize(itemsRef.current[index]),
      getItemKey: (index) => itemsRef.current[index]?.key ?? index,
      overscan: 8,
      anchorTo: 'end',
      followOnAppend: true,
    });
    const virtualItems = virtualizer.getVirtualItems();
    const totalSize = virtualizer.getTotalSize();

    useImperativeHandle(
      ref,
      () => ({
        scrollToKey: (key, options) => {
          const index = itemsRef.current.findIndex((item) => String(item.key) === key);
          if (index < 0) return false;
          virtualizer.scrollToIndex(index, {
            align: options?.align ?? 'center',
            behavior: options?.behavior ?? 'smooth',
          });
          return true;
        },
      }),
      [virtualizer],
    );

    // Keep the latest content pinned to the bottom while the user is there.
    // Older-history prepends are anchored by the virtualizer itself.
    useLayoutEffect(() => {
      const box = scrollRef.current;
      if (!box || !stickToBottomRef.current) return;
      box.scrollTop = box.scrollHeight;
    }, [items, totalSize, scrollRef, stickToBottomRef]);

    return (
      <div className="pish-bubble-list ant-bubble-list">
        <div
          ref={scrollRef}
          className="ant-bubble-list-scroll-box pish-virtual-bubble-scroll"
          onScroll={onScroll}
        >
          <div
            className="ant-bubble-list-scroll-content pish-virtual-bubble-content"
            style={{ height: totalSize, position: 'relative' }}
          >
            {virtualItems.map((virtualItem) => {
              const item = items[virtualItem.index];
              if (!item) return null;
              return (
                <div
                  key={virtualItem.key}
                  data-index={virtualItem.index}
                  ref={virtualizer.measureElement}
                  className="pish-virtual-bubble-row"
                  style={{
                    position: 'absolute',
                    top: 0,
                    left: 0,
                    width: '100%',
                    transform: `translateY(${virtualItem.start}px)`,
                  }}
                >
                  <BubbleRow item={item} role={role} />
                </div>
              );
            })}
          </div>
        </div>
      </div>
    );
  },
);

export default VirtualBubbleList;
