## 改了什么

<!-- 一两句话说清楚这个 PR 做了什么。 -->

## 为什么

<!-- 原先是什么行为、在什么情况下出问题，或者为什么需要这个功能。
     关联 issue 请写 Fixes #123。 -->

## 怎么验证的

<!-- 实际跑过什么：哪个方向的转换、什么工程、什么 SDK/IDE 版本。
     纯逻辑改动写清楚新增/改动了哪些测试。 -->

## 自检

- [ ] `npx tsc --noEmit` 通过
- [ ] `cargo fmt --all -- --check` 通过
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings` 通过
- [ ] `cargo test --workspace --locked` 通过
- [ ] 改了版本号的话，`Cargo.toml` / `Cargo.lock` / `tauri.conf.json` / `package.json` 四处一致
- [ ] 没有把重构和行为改动混在同一个提交里
- [ ] 碰到 [docs/architecture.md](../docs/architecture.md) 里的不变量时，两侧都改了（取消消息字面量、临时目录所有权）
- [ ] 新增外部链接的话，同时更新了 `open_external_link` 的白名单和它的测试
