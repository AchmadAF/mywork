# mywork

## Ruang

Satu aplikasi Windows berisi terminal, file explorer, editor, dan browser, dengan
pengelola agen AI di atasnya. Ditulis dalam Rust dengan GPUI Kit. Kodenya ada di
`ruang/`.

### Memasang

1. Buka [Releases](https://github.com/AchmadAF/mywork/releases) dan unduh
   `Ruang-Setup-x64.exe` (pemasang) atau `Ruang-windows-x64.zip` (portable). Hasil
   build setiap pull request juga ada di halaman Actions, dengan nama artifact
   `Ruang-windows-x64` (tanpa pemasang).
2. Jalankan pemasang, atau ekstrak zip ke folder mana saja lalu jalankan `ruang.exe`.
   Semua file di folder itu harus tetap bersama, karena `ruangd` di dalamnya
   dipasang ke host lain.

Aplikasinya belum ditandatangani, jadi Windows SmartScreen bisa memberi peringatan
saat pertama kali dibuka.

### Cara kerja

- **Host** adalah tempat pekerjaan berjalan: Windows ini, distribusi WSL, atau
  komputer lain lewat SSH. Tambahkan dengan "Tambah host" di kiri atas.
- Di setiap host berjalan `ruangd`, yang memegang terminal dan agen. Jendela boleh
  ditutup; pekerjaan tetap jalan dan muncul lagi saat dibuka.
- **Proyek** adalah folder di sebuah host. "Cari proyek lagi" di menu host membuat
  `ruangd` mencarinya: repository Git dan folder berisi `package.json`, `Cargo.toml`,
  dan sejenisnya, di folder home dan drive tetap. Yang terakhir dipakai tampil lebih
  dulu. Klik kanan untuk memulai agen, membuka terminal, live server, melihat perubahan,
  menyematkan, atau menyembunyikan.
- **Live server**: tombol play di panel browser, atau "Live server" di menu proyek,
  menyajikan folder proyek di `localhost` dan memuat ulang halaman setiap file berubah.
- **Mode tab** (`Ctrl+Shift+M`) menjadikan file, agen, terminal, dan browser tab yang
  masing-masing memenuhi jendela. `F11` untuk layar penuh.
- **Cari** (`Ctrl+Shift+P`) menemukan sesi, proyek, dan perintah.
- **Agen** (Claude Code, Codex, OpenCode, dan program terminal lain) mulai di branch
  dan worktree sendiri, dan meminta izin dulu. Izin bisa dilonggarkan per sesi.
- Pilih beberapa agen untuk satu tugas, lalu **Bandingkan** hasilnya dan pakai satu.
- Alamat `localhost` dari host lain diteruskan otomatis ke browser di dalam aplikasi.

Host SSH harus bisa dimasuki dengan kunci, tanpa kata sandi, dan sudah pernah
dihubungi sekali dengan `ssh` dari terminal Windows. Di menu host ada "Pasang sebagai
layanan" supaya `ruangd` ikut menyala dengan komputernya.

Untuk mendaftarkan agen lain, buat `agents.json` di folder data `ruangd` pada host itu
(`%LOCALAPPDATA%\ruang` di Windows, `~/.local/state/ruang` di Linux):

```json
[
  {
    "id": "agenku",
    "name": "Agenku",
    "command": ["agenku", "--mode", "tui"],
    "prompt": "argument",
    "bypass": ["--yes"]
  }
]
```

`prompt` mengatur cara tugas pertama dikirim: `"argument"`, `{"option": "--prompt"}`,
atau `"typed"` untuk diketikkan. Id yang sama dengan agen bawaan akan menggantikannya.

Pengaturan aplikasinya sendiri ada di `%LOCALAPPDATA%\ruang\config.json`, misalnya
`max_local_agents` (bawaan 2) dan `search` untuk mesin pencari.

Latar di balik panel kaca adalah wallpaper desktop yang diburamkan sekali saat aplikasi
mulai. Gantinya, aurora, bisa dipilih lewat `Ctrl+Shift+P`.

### Pemakaian resource

Diukur di laptop i3-6006U dengan Windows 10, saat diam: jendela sekitar 40 sampai 50 MB
RAM, `ruangd` sekitar 7 MB, dan CPU 0%. Halaman browser memakai WebView2 (sekitar 100 MB)
dan dilepas setelah 5 menit tidak dilihat.

### Pintasan

| Tombol | Fungsi |
| --- | --- |
| `Ctrl+Shift+P` | Cari sesi, proyek, atau perintah |
| `Ctrl+Shift+H` | Beranda |
| `Ctrl+Shift+M` | Mode tab atau panel berdampingan |
| `F11` | Layar penuh |
| `Ctrl+Shift+N` | Agen baru |
| `Ctrl+Shift+T` | Terminal baru |
| `` Ctrl+` `` | Buka atau tutup terminal |
| `Ctrl+Shift+B` | Buka atau tutup browser |
| `Ctrl+Shift+L` | Ke kolom alamat browser |
| `Ctrl+Shift+S` | Buka atau tutup panel kiri |
| `Ctrl+Shift+E` | Ke daftar file |
| `Ctrl+Tab`, `Ctrl+Shift+Tab` | Tab berikutnya, sebelumnya |
| `Ctrl+Shift+W` | Tutup tab |
| `Ctrl+S` | Simpan file |
| `Ctrl+=`, `Ctrl+-` | Perbesar, perkecil teks |

### Bagian kode

- `ruang-app`: jendelanya (`ruang.exe`).
- `ruangd`: daemon di setiap host.
- `ruang-client`: sambungan ke daemon, lokal, WSL, dan SSH.
- `ruang-proto`, `ruang-ipc`: pesan dan saluran di antara keduanya.
- `ruang-term`: emulator terminal.

## Alur kerja

- `main` selalu dalam keadaan lolos CI. Perubahan masuk lewat branch dan pull request.
- Nama branch: `feat/...`, `fix/...`, `ci/...`, `docs/...`.
- Pesan commit mengikuti [Conventional Commits](https://www.conventionalcommits.org/).
- Kompilasi dan tes hanya berjalan di GitHub Actions, tidak di laptop.
- Tag `v*` membuat rilis dengan zip aplikasinya.
