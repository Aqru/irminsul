# auto-artifactarium

a library to parse network packets from a certain turn based anime game!

## use in your projects

not published to crates.io out of caution. add following to your Cargo.toml to use

```toml
[dependencies]
auto-artifactarium = { git = "https://github.com/PJK136/auto-artifactarium" } # optionally add revision
```

for documentation, use `cargo doc`

## forked from

- [hashblen/auto-artifactarium](https://github.com/hashblen/auto-artifactarium)
- [IceDynamix/reliquary](https://github.com/IceDynamix/reliquary)

## related

- [PJK136/stardb-exporter](https://github.com/PJK136/stardb-exporter)
- [juliuskreutz/stardb-exporter](https://github.com/juliuskreutz/stardb-exporter)
- [IceDynamix/reliquary-archiver](https://github.com/IceDynamix/reliquary-archiver)

## in this repository

A copy of [konkers/auto-artifactarium](https://github.com/konkers/auto-artifactarium) at 971b063, without its example
program and formatted for this repository. Changed here:

- The compressed messages of the server are unpacked (`src/oodle.rs`, taken from
  [JiveOff/aaru](https://github.com/JiveOff/aaru) at 51a4a0b under the MIT License).
- The two keys of the game that the library needs are not kept here: `build.rs` takes them from that commit and checks
  their sha256.
