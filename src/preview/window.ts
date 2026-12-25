/** 预览用窗口替身：所有调用都是空操作 */
export class LogicalSize {
  constructor(
    public width: number,
    public height: number
  ) {}
}

export class PhysicalSize {
  constructor(
    public width: number,
    public height: number
  ) {}
}

export class LogicalPosition {
  constructor(
    public x: number,
    public y: number
  ) {}
}

const noop = async () => undefined;
const unlisten = async () => () => {};

export function getCurrentWindow() {
  return {
    label: "main",
    minimize: noop,
    maximize: noop,
    unmaximize: noop,
    toggleMaximize: noop,
    close: noop,
    show: noop,
    hide: noop,
    setFocus: noop,
    isMaximized: async () => false,
    isVisible: async () => true,
    innerSize: async () => ({ width: 1320, height: 860 }),
    outerSize: async () => ({ width: 960, height: 200 }),
    outerPosition: async () => ({ x: 0, y: 0 }),
    scaleFactor: async () => 1,
    setSize: noop,
    setPosition: noop,
    setAlwaysOnTop: noop,
    startDragging: noop,
    onResized: unlisten,
    onMoved: unlisten,
    onCloseRequested: unlisten,
    onDragDropEvent: unlisten,
  };
}

export function getAllWindows() {
  return [getCurrentWindow()];
}
