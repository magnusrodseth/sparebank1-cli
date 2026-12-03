---
status: accepted
---

# Hybrid post-quantum TLS with bundled roots

Bank traffic carries the client secret, refresh tokens and account data, so a recording made today must not become readable once large quantum computers exist.
Use reqwest's `rustls` feature, which selects the aws-lc-rs crypto provider. The `ring` provider cannot offer ML-KEM, so CI fails if `ring` enters the dependency tree.

reqwest enables rustls without its default features. A direct `rustls` dependency turns on `prefer-post-quantum`.
Without it the client lists `X25519MLKEM768` last with no key share, and the bank answers with a HelloRetryRequest (one extra round trip).
With it the client sends `X25519MLKEM768` first and falls back to X25519 for servers without ML-KEM.
A unit test reads the client's ClientHello and fails if `X25519MLKEM768` is not the first group and key share.
On 03.12.2026 a capture of `sb1 hello`, `accounts` and `refresh` showed `api.sparebank1.no` selecting `X25519MLKEM768` in the first ServerHello.

reqwest 0.13 verifies certificates against the operating system's trust store by default.
Keep the bundled Mozilla roots (`webpki-root-certs`) instead, as with reqwest 0.12.
A root added to the OS store, such as a TLS inspection proxy's, would otherwise see the client secret and tokens and remove the post-quantum protection on that path.
Bundled roots also keep minimal Linux containers working without a CA bundle.

aws-lc-rs compiles C code with the system C compiler and needs no cmake on the release targets.
Cross-compiling for aarch64 Linux needs `CC_aarch64_unknown_linux_gnu` and `AR_aarch64_unknown_linux_gnu` set to the cross toolchain.

aws-lc-sys's C code links glibc 2.38 symbols (`__isoc23_strtol`) when built against current glibc headers, which made the v1.3.1 Linux binaries fail on Debian 12 and Ubuntu 22.04.
Release builds for Linux therefore run in a digest-pinned Debian 11 image and fail if a binary has a hard requirement above glibc 2.31.
Debian 11 is past its security support, so a later change can move these builds to another toolchain with the same glibc floor.
