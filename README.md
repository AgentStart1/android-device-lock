# android-device-lock

通过 ADB 协调共享 Android 真机和模拟器的独占测试租约。需要将 `adb` 放在 PATH，并让参与者使用相同的设备端锁路径、租约格式和同步时钟。

## 使用

以下示例需要已连接的设备和设为目标序列号的 `ANDROID_SERIAL`。令牌文件必须位于私有目录，获取前不能已存在。

```bash
set -e
token="$(mktemp -d)/owner.token"
lease=(--serial "${ANDROID_SERIAL:?}" --token-file "$token")
android-device-lock acquire "${lease[@]}" --test-name smoke --max-timeout-seconds 1800
# 在租期内执行设备工作。长任务要在到期前主动续租。
android-device-lock renew "${lease[@]}" --max-timeout-seconds 1800
# 确认本次设备工作都已停止后再释放。
android-device-lock release "${lease[@]}"
```

- `acquire`、`renew` 和 `release` 不托管测试进程。调用方负责停止测试和续租器，并在所有退出路径确认清理。等待和租期默认各为 1800 秒，最短租期 60 秒。`--wait-timeout-seconds 0` 只尝试一次。详见各子命令的 `--help`。
- 默认锁目录为 `/data/local/tmp/android-device-test.lock.d`，可用 `--lock-path` 指向 `/data/local/tmp` 下的独立目录。每次变更在同名 `.guard` 保护下完成，发布时将临时文件重命名为 `lock.json`。未知、损坏或缺失的记录不能据此接管。
- 先清理 guard 再同步设备。仅在能接受断电丢失风险时用 `--no-sync` 跳过设备级 `sync`。退出码 0 才表示命令成功，1 表示等待超时、归属不匹配等失败，2 表示参数、发布或清理等错误。中断和失败后可能已有变更，保留令牌，先检查设备、租约和 guard。重复释放可再次同步，无法核对时保留本地令牌。不要直接删除其他任务的锁。
- `status` 输出只读 JSON，`serve --panel <HTML>` 在标准输入输出上提供 MCP 工具 `android_device_lock_status` 和调用方指定的面板。只读探测支持 `ANDROID_DEVICE_LOCK_PATH`、`ANDROID_ADB_COMMAND` 和 SDK 路径。快照不包含令牌或完整项目路径，不能用作归属凭据。

## 构建、测试与发布

使用稳定版 Rust 和 Bash（Windows 使用 Git Bash 提供的 Bash 与 cygpath）。测试在临时目录中编译并运行模拟工具，无需 Android 设备或 SDK。

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

[GitHub Actions](.github/workflows/ci.yml) 在 Linux、macOS 和 Windows 的 x64、ARM64 环境运行测试。向 `main` 提交 PR 时只检查和测试。推送到 `main` 后还会保存可供 PR 恢复的 Rust 缓存，构建并上传每个平台的可执行文件和 SHA-256 文件。发布 GitHub Release 时从标签重新构建，全部通过后把文件上传到该 Release。

在 Releases 下载对应平台的 `android-device-lock-<linux|darwin|win32>-<x64|arm64>`（Windows 追加 `.exe`）及其 `.sha256` 文件。校验通过后将二进制重命名为 `android-device-lock`（Windows 保留 `.exe`），Unix 还需添加执行权限。未发布版本可在成功的 `main` 工作流中下载同名 artifact 并解压。
