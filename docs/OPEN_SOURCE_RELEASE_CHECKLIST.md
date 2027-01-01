# GitHub public-release checklist

- Repository name: `JitaraVM`
- Suggested short description: see `GITHUB_DESCRIPTION.txt`.
- Main project overview: `README.md` (English) and `README_ZH.md` (Chinese).
- Suggested topics are listed in `docs/GITHUB_REPOSITORY_TEXT.md`.
- Official user-supplied app logo and circular avatar: `assets/brand/jitaravm-logo.png`; original upload retained as `assets/brand/jitaravm-logo-source.png`. See `docs/BRANDING.md`.
- Do not claim Windows 10/11 ARM64 boot works in this pre-alpha snapshot.
- Do not claim full QEMU disk-format compatibility yet: current format probes are bounded. The RAW positioned-I/O file backend is not yet attached to a Guest NVMe controller; other format adapters remain unimplemented.
- Review all source and dependencies before selecting a license. This snapshot deliberately has no project-level `LICENSE`; without a license, GitHub public visibility does not grant users broad reuse rights.
- Add a `LICENSE` only after deciding the intended license and reviewing compatibility with all included and future reused code.
- Inspect repository history for secrets, local paths, private signing keys, and large generated files before publishing.
