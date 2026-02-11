# paradex_rust_bot 简易部署运行指南

# paradex_rust_bot 上手指南（Win11 / macOS / Docker / AWS）

这份文档面向第一次接触该项目的用户，按步骤即可完成：
- 本地配置
- Win11 / macOS 编译运行
- 用 Docker 编译 Linux 版本并放到 AWS 运行
- 明确哪些文件是编译必须、哪些文件是运行必须

---

## 1. 项目结构与文件作用

项目根目录（`paradex_rust_bot`）关键内容：

- `src/`
    - Rust 源码目录，包含 `main.rs`、`paradex.rs`、`config.rs`、`ws_bbo.rs` 等
- `Cargo.toml`
    - Rust 项目依赖和包信息（编译必须）
- `Cargo.lock`
    - 依赖锁版本（建议保留，保证可复现编译）
- `config.toml`
    - 你的交易配置（运行必须）
- `target/`
    - 编译输出目录（编译后自动生成）

---

## 2. 编译需要哪些文件？

最小编译输入（必须）：

- `Cargo.toml`
- `src/`（整个目录）

建议一并保留：

- `Cargo.lock`（避免依赖漂移）
- `config.toml`（便于编译后立即运行）

---

## 3. 编译后运行需要哪些文件？

最小运行集（必须）：

- 可执行文件
    - Win11: `paradex_rust_bot.exe`
    - macOS/Linux: `paradex_rust_bot`
- `config.toml`

可选但建议：

- `log/` 目录（不需要手动创建，程序会自动创建）

注意：运行时默认从**当前工作目录**读取 `config.toml`，所以建议把可执行文件和 `config.toml` 放在同一目录执行。

---

## 4. 配置（config.toml）

必须填写/确认：

- `base_url`（一般用默认就可以了）
- l2的`wallet_address`
- 交易api的`private_key`
- `coin`
- `order_quantity`
- 其余风控参数（点差、深度、延迟等）

安全建议（非常重要）：

- 不要把真实 api的`private_key` 泄露

---

## 5. Win11 本地编译与运行

### 5.1 安装环境

1. 安装 Rust（rustup）
- 打开：https://rustup.rs/
- 按提示安装
1. 验证

```powershell
rustc --version
cargo --version
```

### 5.2 编译

在 PowerShell 进入项目目录：

```powershell
cd C:\你的实际目录\paradex_rust_bot
cargo build --release
```

编译产物：

- `target\release\paradex_rust_bot.exe`

### 5.3 运行

方式一：（命令行运行）

```powershell
cd C:\你的实际目录\paradex_rust_bot
.\target\release\paradex_rust_bot.exe
```

方式二：（便捷方式）

只用：
- `paradex_rust_bot.exe`
- `config.toml`

把这两个文件放到一起（任意目录），双击 `paradex_rust_bot.exe` 运行。

运行后按提示输入循环次数（例如 `100`）并回车。

---

## 6. macOS 本地编译与运行

### 6.1 安装环境

1. 安装 Xcode Command Line Tools（第一次建议先装）

```bash
xcode-select --install
```

1. 安装 Rust

```bash
curl https://sh.rustup.rs -sSf | sh
source "$HOME/.cargo/env"
rustc --version
cargo --version
```

### 6.2 编译

```bash
cd /path/to/paradex_rust_bot
cargo build --release
```

编译产物：

- `target/release/paradex_rust_bot`

### 6.3 运行

```bash
cd /path/to/paradex_rust_bot
./target/release/paradex_rust_bot
```

---

## 7. 用 Docker 编译 AWS 可运行的 Linux 程序（推荐）

目标：在本地用 Docker 产出 Linux 可执行文件，上传到 AWS（EC2）运行。

推荐产物：`x86_64-unknown-linux-musl` 静态二进制（更不依赖系统库版本）。

### 7.1 在本地用 Docker 编译（Windows PowerShell）

在项目目录执行：

```powershell
docker run --rm -v ${PWD}:/home/rust/src -w /home/rust/src messense/rust-musl-cross:x86_64-musl cargo build --release
```

产物路径：

- `target\x86_64-unknown-linux-musl\release\paradex_rust_bot`

### 7.2 在本地用 Docker 编译（macOS / Linux）

```bash
docker run --rm -v "$PWD":/home/rust/src -w /home/rust/src messense/rust-musl-cross:x86_64-musl cargo build --release
```

产物路径：

- `target/x86_64-unknown-linux-musl/release/paradex_rust_bot`

---

## 8. 部署到 AWS（以 EC2 为例）

假设你有一台 Linux EC2。

### 8.1 上传文件

上传 2 个文件即可：

- `paradex_rust_bot`（Linux 可执行文件）
- `config.toml`

### 8.2 在 EC2 上运行

```bash
#给文件添加可执行权限(每个新文件只用授权一次）
chmod +x ./paradex_rust_bot

#运行程序
./paradex_rust_bot
```

程序会提示输入循环次数。

---

## 9. 实际操作流程（程序内）

1. 启动程序
2. 查看打印的当前配置
3. 输入循环次数并回车（如 `1000`）
4. 程序按策略循环执行并打印统计表
5. 当前批次结束后，程序不会退出，会再次提示输入循环次数
6. 需要停止时：`Ctrl + C`

---

## 10. 常见问题

### Q1: 提示读取不到 config.toml

A: 确保运行时当前目录下有 `config.toml`。

### Q2: 能不能只带可执行文件运行？

A: 不能。还需要 `config.toml`。

### Q3: 如何避免泄露私钥？

A: 不要泄露真实 api的`private_key`，改为提交脱敏的。

### Q4: AWS 上运行报权限问题

A: 执行 `chmod +x paradex_rust_bot` （注意目录正确）后再运行。

---

## 11. 最小清单速查

### 本地编译最小清单

- `Cargo.toml`
- `src/`

### 本地/服务器运行最小清单

- `paradex_rust_bot`（或 `paradex_rust_bot.exe`）
- `config.toml`
