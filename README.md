# dxgi-capture

一个基于 DXGI Desktop Duplication 的 Windows 本地截图 HTTP 服务。

## 功能

- 列出显示器
- 截取指定显示器整屏
- 截取指定显示器区域
- 返回 PNG 二进制

## 启动

```bash
cargo run
```

默认监听 `http://127.0.0.1:3000`

## API

- `GET /health`
- `GET /monitors`
- `GET /capture/full?display_id=0`
- `GET /capture/region?display_id=0&x=100&y=100&width=800&height=600`

## 示例

```bash
curl "http://127.0.0.1:3000/monitors"
curl "http://127.0.0.1:3000/capture/full?display_id=0" --output full.png
```

## HDR / 自动色彩管理 / 热插拔

- 当前版本会在启动时探测每个显示器的桌面输出格式，并缓存抓取会话。
- 如果显示器配置、HDR 开关、自动色彩管理、驱动状态发生变化，DXGI Desktop Duplication 可能失效并返回 `desktop duplication access lost`。
- 服务检测到这类问题后会自动整体重初始化，以适配新的显示器配置。
- 对于 HDR / 自动色彩管理链路，如果 DXGI 返回的是当前实现未正确支持的高级颜色路径，服务会明确返回错误
