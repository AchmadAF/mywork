# mywork

## Ruang

Satu aplikasi Windows berisi terminal, file explorer, editor, dan browser, dengan
pengelola agen AI di atasnya. Ditulis dalam Rust dengan GPUI Kit. Kodenya ada di
`ruang/`.

## Alur kerja

- `main` selalu dalam keadaan lolos CI. Perubahan masuk lewat branch dan pull request.
- Nama branch: `feat/...`, `fix/...`, `ci/...`, `docs/...`.
- Pesan commit mengikuti [Conventional Commits](https://www.conventionalcommits.org/).
- Kompilasi dan tes hanya berjalan di GitHub Actions, tidak di laptop.
