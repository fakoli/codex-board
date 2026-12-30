# Licensing and reuse

Codex Board is distributed under the [MIT license](../LICENSE).
The [plugin license](../plugin/LICENSE) carries the same text and the
2026 Fakoli copyright. Keep the copyright and permission notice with
copies or substantial portions of the software. The license includes
the warranty disclaimer.

## Where to find the notices

| Copy | License and credits |
| --- | --- |
| Source or Git marketplace | Open `LICENSE`, `plugin/LICENSE` and `plugin/NOTICE` under the checkout root. For the marketplace, use `installedPath` from `codex plugin add`. |
| Standalone plugin | Open `LICENSE` and `NOTICE` in the `plugin` directory reported by the installer, beside `bin/`. |

[NOTICE](../plugin/NOTICE) credits the named-worker RPC implementation,
scoped file tools and tests adapted from
[Codex Pi Coordination 0.5.0](https://github.com/fakoli/agent-plugins/tree/29322e3c8b97c6f49fd61f628f757c19704ab444/plugins/codex-pi-coordination).
Keep that credit with the plugin when repackaging Board.

## Dependencies and tools

[The Rust package](../board/Cargo.toml) and [the JavaScript package](../plugin/package.json)
declare MIT for Board. [Cargo.lock](../board/Cargo.lock) pins Rust dependencies.
To inspect each package’s declared license and license file from the source root, run

```sh
cargo metadata --locked --format-version 1 --manifest-path board/Cargo.toml
```

Check the recorded versions and their own notices for your target platform.
Keep metadata output private because it can include local paths. Codex, Pi,
Anvil State-RS, build tools, the platform sandbox, model and inference server
each have their own terms.
