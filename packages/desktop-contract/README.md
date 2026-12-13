# @pumas/desktop-contract

Generated wire types and decoders for the desktop contract: the payloads that
cross between the Rust backend, Electron main and preload, and the frontend.
The Electron shell and the frontend both import this one copy.

`generated/` is build output and is not committed. It is produced from the
`pumas-rpc` contract export and `electron/contracts/` by
`electron/scripts/generate-desktop-contract.mjs`, which runs on its own:

- `pnpm install` runs it through this package's `prepare` script (skipped when
  `CI` is set; CI generates it in a dedicated step);
- every frontend and Electron script that reads the contract first runs
  `ensure:desktop-contract`, which exports again only when the inputs recorded
  in `generated/desktop-contract.inputs.json` differ from the checkout.

Generating needs the Rust toolchain from `rust-toolchain.toml`; the first run
in a checkout compiles the exporter. To force a fresh export, run
`pnpm --dir electron run generate:desktop-contract`. Do not edit the generated
files by hand.

See [Electron](../../electron/README.md#generated-catalog-and-download-contract)
for the contract's ownership, validation rules and CI handling.
