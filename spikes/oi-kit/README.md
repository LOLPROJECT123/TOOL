# oi-kit spike (#49)

A throwaway experiment. The report is in [docs/eval-oi-kit.md](../../docs/eval-oi-kit.md).
It is its own Cargo workspace, is not part of the gateway and is not built by CI.

```sh
cargo test                                   # feature off: nothing of the toolkit is compiled
cargo test --features oi -- --nocapture      # six loopback tests, prints the measurements
```

The tests talk only to a scripted server on 127.0.0.1. No key and no real provider is used.
