# 用 Cloudflare R2 发布签名更新

客户端未配置 `updateFeedUrl` 时继续检查 GitHub Releases。启用自定义源前，先安装包含此更新器的原生程序。仅靠旧版热包不能给旧二进制增加验签能力。

## 1. 准备专用发布桶

使用当前受支持的 Node.js 和 [Wrangler CLI](https://developers.cloudflare.com/r2/reference/cli-commands/)。Wrangler 模式要求 `wrangler` 在 PATH 中。

```sh
npm install -g wrangler
wrangler login
wrangler r2 bucket create hud-releases
```

在 Cloudflare 控制台打开 R2 → 该桶 → Settings → Custom Domains，连接自己管理的域名。等 HTTPS 生效后再发布。参见[自定义域名配置](https://developers.cloudflare.com/r2/buckets/public-buckets/)。域名公开后应把桶中全部对象视作公开数据。别在桶内存放签名密钥、凭证、配置或客户资料。CDN 规则应绕过 `channels/*` 缓存，保留版本化对象的缓存头。

## 2. 签名与私有配置

在发布机执行一次 `node scripts/r2-keygen.cjs`。默认目录为 `~/.t3/private`（0700），PKCS#8 私钥 `r2-release-signing.key.pem` 权限为 0600。将 `r2-release-signing.pub.b64` 的内容通过可信渠道分发给客户端。离线备份私钥。仅在计划轮换且已安排客户端换钥时使用 `--force`。测试可指定 `--out-dir`。

**不要把私有配置、私钥或 R2 凭证放入源码仓或上传到桶。** 在发布机创建 `~/.t3/private/r2-release.json`（建议 0600），替换示例域名，按实际兼容测试填写最低原生版本。

```json
{
  "bucket": "hud-releases",
  "publicBaseUrl": "https://updates.example.com",
  "channel": "stable",
  "minNativeVersion": "1.5.3",
  "privateKeyPath": "r2-release-signing.key.pem",
  "uploadMode": "wrangler"
}
```

可用 `--config` 或 `R2_RELEASE_CONFIG` 指定配置文件。相对私钥路径相对于配置文件目录。参数优先于环境变量，环境变量优先于配置。支持 `--bucket`、`--public-base-url`、`--channel`、`--min-native-version`、`--private-key-path`、`--upload-mode`、`--account-id` 等，对应 `R2_BUCKET`、`R2_PUBLIC_BASE_URL`、`R2_CHANNEL`、`R2_MIN_NATIVE_VERSION`、`R2_PRIVATE_KEY_PATH`、`R2_UPLOAD_MODE`、`R2_ACCOUNT_ID`。例如公共地址带 `/hud` 时对象也写入 `hud/` 前缀。

免 Wrangler 发布时设置 `uploadMode` 为 `s3`，在私有配置中加 `accountId`。用仅限本桶的令牌取得 S3 凭证，在发布进程环境中注入 `R2_ACCESS_KEY_ID` 和 `R2_SECRET_ACCESS_KEY`。脚本使用 [R2 S3 API](https://developers.cloudflare.com/r2/api/s3/api/) 的 `auto` 区域及 SigV4，禁止上传重定向。`none` 是默认模式，只生成本地文件。

## 3. 构建、预演与发布

```sh
node scripts/r2-publish-release.cjs --channel beta --dry-run --out-dir "$(mktemp -d)"
node scripts/r2-publish-release.cjs --channel beta --notes "预发布验证"
node scripts/r2-publish-release.cjs --channel stable --notes "正式发布"
```

脚本从项目根目录（可用 `--source-dir` 更换）读取 `package.json` 版本并复用 `build-hud-update.cjs` 的文件白名单及语法校验。两个频道都用严格的 `X.Y.Z`，不用 `-beta` 后缀。未指定最低原生版本时取本次发行版本，可能使旧客户端无法热更。只在确认旧程序兼容时调低。预演也会签名、自验签并输出文件大小和 SHA-256。默认输出到新临时目录，不覆盖现有同名文件。

每个版本的文件内容必须固定。两个频道共享 `releases/vX.Y.Z/`，晋升时保持所有文件完全相同，修改内容应升版本。脚本先上传版本化资产（缓存一年），全部成功后才上传 `channels/<channel>/latest.json`（禁止缓存）。中途失败请检查已上传对象，避免用不同内容覆盖已缓存版本。

若需要原生升级，准备面向目标版本的完整离线发布目录。根目录须有 `hud-release.json`（含匹配的 `version`）、`scripts/upgrade-hud.cjs`、相应源码、可执行二进制及其余安装依赖。逐版核对升级脚本支持的起始版本和目标版本。发布工具仅计算整包字节数和摘要，发布前在隔离环境验证离线包可用。示例在专用发布目录外执行，目录内仅放审核过的公开文件。

```sh
version=$(node -p 'require("./package.json").version')
archive="t3-hub-v${version}-darwin-arm64.tar.gz"
COPYFILE_DISABLE=1 tar --format=ustar -czf "$archive" -C "$RELEASE_DIR" .
node scripts/r2-publish-release.cjs --archive "$archive" --min-native-version "$version" --channel beta --dry-run
node scripts/r2-publish-release.cjs --archive "$archive" --min-native-version "$version" --channel beta
```

`--no-hot --archive <文件>` 可仅发整包。使用单层 gzip 和普通 ustar 文件、目录，不带外层包装目录。客户端拒绝链接、设备、绝对路径、父目录跳转、扩展条目、重复文件和超过 32 层的路径。上限为清单 256 KiB、热包 4 MiB、整包 64 MiB、展开流 256 MiB、8192 个条目。

## 4. 客户端与运维

合并以下字段到 `~/.t3/hud-plugin/config.json`，保留原有配置。换成实际公钥。仅在有独立 CDN 时填写额外主机名，禁止通配符、端口或 URL。

```json
{
  "updateFeedUrl": "https://updates.example.com",
  "updateChannel": "stable",
  "updatePublicKey": "<32 字节 Ed25519 原始公钥的标准 Base64>",
  "updateAllowedHosts": [],
  "autoHotUpdate": true
}
```

`config:set` 也能写入上述字段。限制配置写入权限和本机 RPC 访问。托管部署建议用进程环境固定信任配置，四项分别为 `T3_HUB_UPDATE_FEED_URL`、`T3_HUB_UPDATE_CHANNEL`、`T3_HUB_UPDATE_PUBLIC_KEY`、`T3_HUB_UPDATE_ALLOWED_HOSTS`（逗号分隔或 JSON 数组）。环境变量覆盖同名配置。检查时重新读取文件，变更后手动检查可跳过后台缓存。移除或清空源地址并清除相应环境覆盖可恢复 GitHub 路径。

- `hub:update:check` 验证频道、版本、资产地址及签名。签名载荷取掉顶层 `signature`，按 UTF-8 字节序递归排列对象键，数组保序，数字限安全整数，以紧凑 JSON 的 UTF-8 字节签名。凭据错误或清单被改动会返回 `UPDATE_INVALID`，不会退回 GitHub。
- 后台检查发现新版本后，原有桌面空闲策略触发 `hub:update:apply`，包含 `expectedVersion` 和 `auto: true`。关闭 `autoHotUpdate` 可禁用自动应用。客户端重新验签并逐项比对长度和摘要。
- `mode: hot` 要求原生程序满足最低版本。备份和写入恢复日志后重载 HUD，确认成功才返回 `updated`。若宿主不可用会返回 `HUD_UNAVAILABLE`。出现 `recoverable` 时保留备份及日志，使用手动恢复。上线前须验证目标宿主重载 UI 时会保留处理此次更新的守护进程。会销毁该进程的宿主应先使用仅整包发布。
- `mode: staged` 仅下载当前平台整包并暂存到 `~/.t3/hub/staged/vX.Y.Z/`，保持当前运行版本。没有兼容资产时状态为 `unsupported`。以 RPC 返回的 `status: staged` 或 `staged-ready.json` 为准，旧界面可能不认识该状态。核对版本和路径，待工作保存、正常退出 T3 后，先用目录里的 `node scripts/upgrade-hud.cjs --check` 检查，再人工执行返回的 `applyCommand`。客户端不会执行安装命令或重启 T3。相同版本的目录不会被覆盖，重试前先核对已有文件。
