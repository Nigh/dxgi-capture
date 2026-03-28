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
