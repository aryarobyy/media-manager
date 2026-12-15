# Pemutar video bawaan

Target implementasi adalah Rust 2021, gtk4-rs 0.9, libadwaita-rs 0.7, GTK 4.14 dan libadwaita 1.5 pada Ubuntu 24.04. Haruna menjadi referensi perilaku dan cakupan fitur. Desain GTK, kode, teks antarmuka, dan aset dibuat sendiri. Nama aksi dan tombol di bawah dipakai sebagai spesifikasi pengujian. Lisensi distribusi libmpv perlu ditinjau saat mengemas aplikasi karena lisensi dapat bergantung pada konfigurasi build. [Haruna di KDE](https://apps.kde.org/haruna/) · [Repositori Haruna](https://invent.kde.org/multimedia/haruna) · [Lisensi mpv 0.37](https://github.com/mpv-player/mpv/blob/v0.37.0/Copyright)

## Integrasi dengan pustaka media

- `src/grid.rs` memakai `GridView::activate` dengan aktivasi klik tunggal dimatikan. Pertahankan klik tunggal untuk memilih, serta klik ganda dan Enter untuk membuka. Resolusi indeks tetap menggunakan model saat aksi terjadi. Gunakan `scan::kind_of` untuk merutekan `Kind::Video` ke callback dari `main.rs` dan gambar ke peluncur GIO yang sudah ada. Semua operasi tetap memakai path absolut dari sumber aktif. Model saat ini menyimpan path sebagai string UTF-8 lossy. Nama Linux dengan byte non-UTF-8 perlu perbaikan model grid tersendiri agar dapat dibuka secara andal.
- `src/main.rs` membuka satu `adw::Window` nonmodal, terdaftar pada aplikasi dan transient terhadap jendela pustaka. Aktivasi video lain menggunakan jendela yang sama dan mengganti media setelah menyimpan posisi sebelumnya. Saat pemutar ditutup, kembalikan fokus ke grid tanpa membangun ulang pilihan, filter, atau posisi gulir. Simpan referensi lemah ke pustaka dan pemutar di state aplikasi. Saat aplikasi diaktifkan kembali, gunakan referensi pustaka untuk menampilkan grid bila jendela aktif sudah ditutup. Saat jendela induk ditutup, jalankan teardown pemutar juga.
- `src/grid.rs` menghentikan dan membatalkan preview hover saat video diaktifkan dan ketika pustaka kehilangan fokus. Mulai kembali hanya setelah ada interaksi hover baru di pustaka yang aktif. Jeda hover 150 ms, batas satu preview, cache durasi, dan `gtk::MediaFile` tetap berlaku untuk grid. `src/thumb.rs` tetap bertanggung jawab atas thumbnail grid melalui FFmpeg. `src/scan.rs` tetap menjadi sumber klasifikasi file.
- UI.md menetapkan peluncuran melalui aplikasi sistem. Rencana ini mengubah aktivasi video, dengan aksi menu **Buka dengan aplikasi sistem** untuk video pada Tahap 1. Gunakan toast pustaka untuk kegagalan membuka jendela dan status yang dapat dibaca di jendela pemutar untuk kegagalan memuat media.

## Arsitektur yang dipilih

**FFI tipis ke libmpv sistem dengan Render API OpenGL dan `gtk::GLArea`.** Pakai ABI header Noble (mpv 0.37, Client API 2.2). `build.rs` memeriksa `mpv >= 2.2` dan `mpv < 3` via `pkg-config` dan mengeluarkan metadata link. Tambahkan `pkg-config` sebagai build-dependency dan `libloading` sebagai dependency Linux untuk resolver GL. Definisikan ABI yang dipakai dari `client.h`, `render.h`, dan `render_gl.h` dengan tipe C dan `#[repr(C)]`. Cocokkan layout payload event, enum, dan kode galat dengan header. Semua pointer mentah dan callback C berada di `src/mpv.rs`. `libmpv2` 6 juga menyediakan fitur `render`, tetapi rencana ini memilih FFI agar jalur inisialisasi, callback dan teardown mengikuti ABI paket VM secara eksplisit. [libmpv-dev di Noble](https://packages.ubuntu.com/noble/libmpv-dev) · [Client API 0.37](https://github.com/mpv-player/mpv/blob/v0.37.0/libmpv/client.h) · [libmpv2 6](https://docs.rs/crate/libmpv2/6.0.0/features)

| File saat implementasi | Tanggung jawab |
| --- | --- |
| `src/mpv.rs` | Handle, render context, resolver GL, command async, observasi properti, event yang sudah disalin ke tipe Rust, dan teardown. Handle dan render context milik main thread. |
| `src/player.rs` | Jendela, state sesi, aksi, kontrol, timer overlay dan koordinasi resume. |
| `src/main.rs`, `src/grid.rs`, `src/ops.rs` | Injeksi callback aktivasi, registrasi jendela pada aplikasi, lifecycle hover dan aksi aplikasi sistem melalui GIO. |
| `src/db.rs` | Migrasi aditif dan operasi resume pada koneksi SQLite aplikasi. |
| `src/style.css` | Scrim kontrol, latar hitam, fokus terlihat, dan tata letak yang responsif. |
| `Cargo.toml`, `build.rs` | Dependensi resolver dan pemeriksaan/link ABI. |

```text
adw::Window
└── adw::ToastOverlay
    └── adw::ToolbarView
        ├── adw::HeaderBar (judul file dan tutup dalam mode berjendela)
        └── gtk::Overlay
            ├── gtk::GLArea (latar hitam)
            ├── overlay status memuat atau gagal
            ├── gtk::Revealer bawah (seek, waktu, play/pause, mute, volume, fullscreen)
            └── overlay status singkat (OSD lanjutan pada Tahap 2)
```

### Render, event, dan lifecycle

1. Pastikan `LC_NUMERIC=C` setelah inisialisasi GTK, dengan kategori locale lain tetap mengikuti sistem. Buat `mpv_handle`, set `vo=libmpv` dan `hwdec=no` untuk baseline VM, matikan konfigurasi pengguna, OSC, input bawaan, `resume-playback` dan `save-position-on-quit`, lalu `mpv_initialize`. GTK memiliki seluruh input. Daftarkan observasi untuk `pause`, `time-pos`, `duration`, `seekable`, `volume` dan `mute`. Gunakan argv untuk `mpv_command_async` serta ID permintaan untuk mencocokkan jawaban. Data yang dirujuk oleh `mpv_wait_event` disalin sebelum panggilan berikutnya.
2. Pada `realize` setelah GTK membuat konteks, panggil `make_current()` dan periksa `error()`. Resolusi prosedur melalui `libloading`. Jika `eglGetCurrentContext()` valid, gunakan `eglGetProcAddress` dari `libEGL.so.1`; untuk konteks GLX yang terdeteksi dengan `glXGetCurrentContext()` gunakan `glXGetProcAddressARB` dari `libGLX.so.0`. Pakai ekspor simbol `libOpenGL.so.0` untuk fungsi inti desktop GL bila resolver mengembalikan null. Sebelum widget direalisasikan, batasi API dengan `set_allowed_apis(gdk::GLAPI::GL)` dan minta versi 3.3 dengan `set_required_version(3, 3)`. Pertahankan library dan data resolver sepanjang umur render context. Buat render context API `opengl` sebelum mengirim `loadfile`. Diagnostik harus membedakan GL gagal dari file gagal dibuka. [OpenGL API mpv 0.37](https://github.com/mpv-player/mpv/blob/v0.37.0/libmpv/render_gl.h) · [GtkGLArea GTK 4.14](https://github.com/GNOME/gtk/blob/4.14.5/gtk/gtkglarea.c)
3. Pakai `UnixStream::pair()` nonblocking sebagai jembatan ke `glib::source::unix_fd_add_local`. Kedua callback mpv hanya menandai bit event/frame pada `AtomicU8` dan membangunkan source dengan satu byte pada transisi kosong ke berisi. Source GTK menguras socket hingga `WouldBlock`, menukar bit ke nol, menguras `mpv_wait_event(0)` sampai `MPV_EVENT_NONE` untuk bit event, dan meminta render untuk bit frame. Jika socket penuh, source sudah punya notifikasi yang dapat dibaca. Ulangi penulisan yang terinterupsi. Daftarkan source sebelum callback. Jaga callback C bebas panic dan batasi pekerjaannya pada notifikasi. Gunakan weak refs dan ID sesi untuk pekerjaan yang tertunda.
4. Gunakan `auto_render=false`. Pada sinyal `render`, baca framebuffer GTK yang sedang terikat (`GL_FRAMEBUFFER_BINDING`) dan kirim `MPV_RENDER_PARAM_OPENGL_FBO`. Gunakan ukuran alokasi × `scale_factor()` dalam piksel seperti GTK 4.14, lewati ukuran nol, dan minta redraw ketika ukuran atau skala berubah ketika video dijeda. Set `MPV_RENDER_PARAM_FLIP_Y=1` seperti pada integrasi GLArea Celluloid dan uji orientasi dengan video bertanda. GTK menyajikan tekstur. Tahap 1 memakai mode render biasa, tanpa `ADVANCED_CONTROL` atau pelaporan swap. Pisahkan panggilan client dari callback render dan ukur respons UI serta sinkronisasi A/V sebelum mengubah timing. [Render API mpv 0.37](https://github.com/mpv-player/mpv/blob/v0.37.0/libmpv/render.h) · [Celluloid 0.26 di Noble](https://packages.ubuntu.com/source/noble/celluloid) · [Render GTK4 di Celluloid](https://github.com/celluloid-player/celluloid/blob/master/src/celluloid-model.c#L1191-L1208)
5. Teardown idempoten pada tutup atau `unrealize`. Simpan posisi terakhir yang valid, tandai sesi tutup, lepas kedua callback dan source GLib, bebaskan render context saat GLArea masih current dan sebelum handler default `unrealize`, lalu hancurkan handle. Simpan userdata, descriptor yang dipakai callback dan library GL sampai mpv selesai menghentikan callback. Jika widget direalisasikan ulang, buat sesi render baru sebelum memuat kembali media. Uji tutup ketika masih loading, pindah file cepat dan buka kembali beberapa kali.

### Kontrol GTK dan resume

- Dalam mode berjendela, panel bawah terlihat. Fullscreen memakai `fullscreen()`/`unfullscreen()` dan properti `fullscreened` untuk menyinkronkan tampilan dengan compositor. Sembunyikan header di fullscreen. Gunakan motion controller dan `Revealer` untuk mengembalikan kontrol pada gerak pointer, tombol navigasi, atau masuk ke area bawah. Sembunyikan setelah 2 detik tanpa interaksi saat video diputar dan kontrol tidak sedang menerima fokus, drag, atau menampilkan popover. Biarkan kontrol terlihat saat jeda. Gunakan label aksesibel, tooltip, urutan Tab dan fokus terlihat. Saat panel tersembunyi, Tab menampilkan panel sebelum fokus masuk. Escape menutup popover terlebih dulu, lalu keluar dari fullscreen. [GtkWindow fullscreen](https://docs.gtk.org/gtk4/method.Window.fullscreen.html) · [GtkRevealer](https://docs.gtk.org/gtk4/class.Revealer.html) · [GNOME HIG untuk kontrol overlay](https://developer.gnome.org/hig/patterns/controls/overlaid.html)
- Definisikan aksi jendela dan pasang `EventControllerKey` pada permukaan video. Untuk aksi lintas fokus, gunakan controller lingkup jendela pada fase bubble. Cegah pemanggilan ganda dengan menghentikan propagasi setelah aksi ditangani. Tombol Panah pada seek bar atau skala volume mengikuti perilaku widget. Space pada tombol mengaktifkan tombol tersebut. Lewatkan input yang tidak ditangani, modifier lain, dan input dari entry/dialog. Shortcut Tahap 1 pada video adalah Space (play/pause), ←/→ (mundur/maju 5 detik), ↑/↓ (volume ±5 poin), F (fullscreen), M (mute). [GtkEventControllerKey](https://docs.gtk.org/gtk4/class.EventControllerKey.html) · [GtkShortcutController](https://docs.gtk.org/gtk4/class.ShortcutController.html)
- Gunakan waktu/durasi dari mpv. Pisahkan perubahan slider karena observasi dari perubahan oleh pengguna. Saat drag, timecode mengikuti thumb dan pembaruan mpv tak mengambil alih thumb. Komit satu seek absolut saat dilepas. Klik dan input keyboard juga bisa menjalankan seek melalui aksi yang sama. Clamp posisi ke durasi. Nonaktifkan seek saat media belum siap atau tidak seekable. Tampilkan `m:ss` atau `h:mm:ss` melalui helper yang menerima detik. Durasi grid berasal dari GTK dalam mikrodetik sehingga konversinya eksplisit.
- Tambah tabel `playback_resume` di `Db::open` dengan `CREATE TABLE IF NOT EXISTS`. Kolom `path TEXT PRIMARY KEY NOT NULL`, `position_ms INTEGER NOT NULL`, `duration_ms INTEGER NOT NULL`, `file_size INTEGER NOT NULL`, dan `mtime_ns INTEGER NOT NULL`. Pakai ejaan path absolut yang sama dengan grid dan operasi rename/move. Metadata mencegah resume file yang berbeda di path lama. Gunakan `INSERT … ON CONFLICT(path) DO UPDATE` berparameter. `Db::rename_path` memindahkan record bersama membership dalam satu transaksi, dengan record lama mengungguli record tujuan yang basi. Setelah move yang mengubah metadata, validasi identitas sumber dan perbarui metadata tujuan sesuai hasil GIO. `Db::forget_path` menghapus record saat Trash berhasil. Jika file sedang terbuka ketika diubah, sinkronkan path sesi setelah rename/move dan cegah penyimpanan ulang setelah Trash. [SQLite UPSERT](https://sqlite.org/lang_upsert.html) · [SQLite transactions](https://sqlite.org/lang_transaction.html)
- Baca resume sebelum memuat, lalu jalankan seek sekali untuk sesi yang cocok ketika `FILE_LOADED` dan properti seekable/durasi siap. Tahan autoplay dan tampilkan overlay loading sampai seek resume diterima dan posisi target tersedia. GLArea tetap terpasang di bawah overlay. Batasi waktu tunggu supaya media yang tak dapat di-seek tetap dapat diputar. Jika posisi invalid atau seek gagal, mulai dari awal. Simpan snapshot valid setiap 10 detik saat posisi berubah, saat jeda, ganti file, dan tutup. Untuk kebijakan awal, hapus resume saat pengguna meninggalkan video di bawah 5 detik, dalam 5 detik terakhir, atau saat EOF normal. Pertahankan checkpoint valid saat terjadi galat decode atau pembukaan file. Posisi tidak ditulis selama loading, drag, atau seek yang belum terkonfirmasi. Serialkan pergantian media saat load belum terkonfirmasi dengan menahan permintaan terbaru. Ikat `START_FILE`/`END_FILE` melalui `playlist_entry_id` dan cocokkan `FILE_LOADED` dengan urutan event sesi aktif. Catat ID balasan perintah dan tunggu posisi sesudah seek sebelum menyimpan checkpoint. DB tetap di main thread seperti sekarang, dengan write kecil yang dibatasi frekuensinya. Kegagalan SQLite dilaporkan tanpa menghentikan playback.

### Paket VM dan pemeriksaan

```sh
sudo apt update
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libmpv-dev libegl1 libglx0 libopengl0 ffmpeg
pkg-config --modversion gtk4 libadwaita-1 mpv
cargo build
cargo test
```

`libmpv-dev` berasal dari Universe dan menyediakan header serta link untuk libmpv. Paket runtime libmpv di Noble adalah `libmpv2`. EGL/GLX/OpenGL memerlukan driver GL yang berfungsi, termasuk Mesa software GL bila VM tidak punya GPU. Pada VM Mesa, pasang `libgl1-mesa-dri` bila driver software belum tersedia. `ffmpeg` juga sudah dipakai untuk thumbnail grid. `yt-dlp` dan `mediainfo-gui` opsional untuk Tahap 3. Untuk URL, periksa versi yt-dlp saat fitur diimplementasikan karena dukungan situs dapat berubah. Ikuti persyaratan runtime JavaScript/EJS untuk YouTube sesuai versi helper yang dipilih. Uji di sesi desktop VM yang sebenarnya dengan Wayland dan X11 yang tersedia. `cargo build` dan `cargo test` dijalankan dengan exit status asli, karena pipeline filter di `check.sh` dapat menyembunyikan kegagalan. [GTK di Noble](https://packages.ubuntu.com/noble/libgtk-4-dev) · [libadwaita di Noble](https://packages.ubuntu.com/noble/libadwaita-1-dev) · [libmpv di Noble](https://packages.ubuntu.com/noble/libmpv-dev)

## Urutan implementasi dan kriteria lulus

1. **Tahap 1 · playback lokal.** Mulai dari build bersih sesudah memasang paket, sambungkan GLArea sampai satu video MP4 dapat diputar, lalu pasang kontrol, integrasi grid dan resume. Uji klik ganda/Enter pada MP4 dan MKV, klik tunggal hanya memilih, gambar masih membuka lewat GIO, serta aksi eksternal video. Uji Space/←/→/↑/↓/F/M, seek klik/drag, mute/volume, resize, fullscreen keluar via Escape, video dengan rasio tak biasa dan orientasi yang dapat dicek, dan video rusak. Uji pemutaran ulang setelah tutup, pindah video saat loading, near-EOF dan EOF, resume setelah restart, rename/move/trash, serta DB lama dengan album dan tag. Smoke test pada 1× dan 2× bila tersedia dan cek audio saat hover/pemutar berganti.
2. **Tahap 2 · kontrol lanjutan dan antrean lokal.** Tambahkan metadata, chapter dan marker, track, subtitle/audio, speed/loop, screenshot, OSD dan input mouse lanjutan. Buat antrean dari snapshot video pada folder/album/tag yang sedang aktif, lalu tambah navigasi, pencarian, pengurutan dasar dan recent. Uji campuran video dengan/tanpa chapter, track internal/eksternal, berkas berbeda panjang, serta pergantian item ketika scrub atau popover aktif.
3. **Tahap 3 · fitur yang memerlukan integrasi atau preferensi lebih luas.** Cakupannya meliputi thumbnail timeline, streaming URL dan integrasi `yt-dlp`, playlist bertab, hardware decoding, MPRIS, integrasi desktop, editor shortcut dan mouse, serta perintah mpv kustom. Thumbnail timeline memakai FFmpeg terpisah dari pemutaran, cache per interval waktu, dan pembatalan hasil lama. Untuk decoding hardware, ukur mode copy terlebih dahulu, lalu evaluasi zero-copy pada Wayland dan X11 dengan fallback software otomatis. [mpv 0.37 manual](https://github.com/mpv-player/mpv/blob/v0.37.0/DOCS/man/options.rst) · [yt-dlp](https://github.com/yt-dlp/yt-dlp) · [yt-dlp EJS](https://github.com/yt-dlp/yt-dlp/wiki/EJS)

## Checklist kesetaraan fitur

Tahap menunjukkan rilis pertama yang menargetkan fitur. Detail Haruna diacu dari perilaku aplikasi KDE dan sumber repo. Default Haruna dibedakan dari tombol Tahap 1 di aplikasi ini.

| Fitur | Ada di Haruna (detail) | Rencana kita | Tahap (1/2/3) |
| --- | --- | --- | :---: |
| Pemutaran lokal | Pembuka file dan playback lewat libmpv | Buka video dengan klik ganda/Enter dari grid dan putar otomatis | 1 |
| Play/pause | Tombol, Space dan klik tunggal pada video | Tombol dan Space; klik tunggal video pada Tahap 2 | 1 |
| Seek bar dan waktu | Posisi dan durasi, seek klik/drag, tampilan waktu | Seek absolut, elapsed/total dan waktu saat drag | 1 |
| Seek relatif | Tiga langkah, 5/15/30 detik pada pengaturan awal | ±5 detik di Tahap 1; langkah sedang/besar yang dapat diatur pada Tahap 3 | 1 |
| Volume dan mute | Slider, tombol, shortcut, langkah volume yang dapat diubah | 0–100 dan mute; preferensi langkah/default dan opsional volume di atas 100 pada Tahap 3 | 1 |
| Fullscreen | Tombol/menu, F, Escape, klik ganda video, opsi mulai fullscreen | Fullscreen jendela dengan tombol/F/Escape; gestur Tahap 2 dan preferensi mulai fullscreen Tahap 3 | 1 |
| Kontrol fullscreen | Kontrol muncul saat dibutuhkan dan kursor dapat disembunyikan | Overlay auto-hide; sembunyikan kursor bersama kontrol pada Tahap 2 | 1 |
| Resume posisi | Penyimpanan posisi per media, pengaturan pemulihan dan lompat ke posisi tersimpan | SQLite per file dan resume otomatis; aksi manual di Tahap 2 dan preferensi di Tahap 3 | 1 |
| Status pemuatan dan galat | Animasi memuat dan umpan balik | Status loading dan galat; indikator loading bertema pada Tahap 3 | 1 |
| Stop dan restart | Aksi stop di menu Playback dan restart | Tombol/aksi stop dan restart dari awal | 2 |
| Langkah per frame | Frame maju dan mundur | Aksi mpv `frame-step`/`frame-back-step` saat jeda | 2 |
| Kecepatan dan reset | Kecepatan naik, turun, normal | Kontrol `speed`, indikator × dan reset | 2 |
| A–B loop | Satu aksi menandai A, B, lalu menghapus batas | Aksi siklik dengan titik pada timeline | 2 |
| Loop file, loop playlist, shuffle | Pilihan pengulangan dan acak | Gunakan `loop-file` untuk file dan kendalikan urutan antrean GTK untuk loop/shuffle | 2 |
| Playback saat akhir media | Maju otomatis, ulang playlist/item, berhenti setelah item atau setelah item terakhir | Maju sesuai antrean; opsi berhenti setelah item atau setelah item terakhir pada Tahap 3 | 2 |
| Chapter | Menu judul chapter, marker, navigasi sebelumnya/berikutnya | `chapter-list`, marker `GtkScale`, judul/waktu tooltip dan menu lompat | 2 |
| Klik tengah pada seek bar | Lompat ke chapter berikutnya | Gestur khusus seek bar | 2 |
| Thumbnail seek | Preview di hover/drag beserta timecode dan judul chapter; drag juga memperbarui video utama | Worker lokal FFmpeg, cache per bucket, scrub utama bertahap dan komit presisi saat lepas; evaluasi dukungan URL per sumber | 3 |
| Auto-skip chapter | Pencocokan kata judul chapter dengan opsi skip dan OSD | Preferensi kata, pemicu saat chapter berubah dan guard untuk chapter beruntun | 3 |
| Track audio | Menu, siklus berikut/sebelumnya, preferensi bahasa | Pilih `aid` dari `track-list`; preferensi bahasa Tahap 3 | 2 |
| Audio eksternal dan delay | Cakupan kontrol khusus belum terverifikasi; perintah mpv kustom dapat mengaksesnya | Tambahkan setelah fungsi track dasar, memakai `audio-add` dan `audio-delay` | 3 |
| ReplayGain | Mode dan pengaturan preamp, clipping dan fallback | Panel audio lanjutan berbasis opsi mpv yang tersedia | 3 |
| Track subtitle | Track primer dan sekunder, tampil/sembunyikan dan siklus track internal/eksternal | `sid`, `secondary-sid`, `sub-visibility`, daftar track dengan bahasa dan judul | 2 |
| Subtitle eksternal | Dialog untuk menambah berkas subtitle, pemilihan otomatis dan pencarian folder | `sub-add` untuk file lokal; pencarian dan aturan otomatis Tahap 3 | 2 |
| Bahasa dan aturan subtitle | Bahasa pilihan, track pilihan, auto-select dan pencarian subfolder | Padankan bahasa dan preferensi dengan mpv 0.37 dan uji beberapa track | 3 |
| Sinkronisasi dan navigasi subtitle | Geser timing serta lompat ke cue sebelumnya/berikutnya | `sub-delay` dan `sub-seek` | 2 |
| Ukuran dan posisi subtitle | Pintasan untuk ukuran dan naik/turun | Aksi runtime `sub-scale` dan `sub-pos` | 2 |
| Gaya subtitle | Font, warna, outline/border style, latar/shadow dan pengaturan perenderan | Ukuran, bold/italic, border, shadow dan render di black bars sesuai dukungan 0.37. Uji SRT/ASS dan periksa ketersediaan opsi sebelum menampilkan | 3 |
| Transcript | Panel subtitle dan akses dari menu atau Ctrl+P | Panel cue dan seek dari baris; mulai dari subtitle teks yang dapat diparse, cek cakupan track internal dan format gambar | 3 |
| Screenshot | Aksi S, format dan templat nama yang bisa diatur | Command `screenshot-to-file`, notifikasi lokasi dan error; preferensi format/nama Tahap 3 | 2 |
| Informasi media | Metadata dasar di playlist, dengan aksi ke MediaInfo eksternal jika terpasang | Dialog jalur/judul/durasi/resolusi/codec/track dari mpv, serta aksi MediaInfo Tahap 3 | 2 |
| Transformasi gambar | Pan, zoom/reset, rotasi CW/CCW | Aksi properti video dan reset | 2 |
| Koreksi gambar | Brightness, contrast, gamma, saturation dan reset | Kontrol nilai dan reset setiap properti | 2 |
| Deinterlace | Toggle D | Toggle `deinterlace` dan indikator | 2 |
| OSD | Umpan balik volume, kecepatan, aksi, nama/judul file; pengaturan tipe aksi dan tampilan | OSD GTK singkat; font, ukuran, durasi dan toggle per aksi Tahap 3 | 2 |
| Aksi klik | Klik tunggal kiri play/pause, ganda kiri fullscreen, kanan menu, tengah mute dan tengah ganda pengaturan | Gesture permukaan video; tahan aksi tunggal dalam jendela klik ganda agar pengenalan tidak memicu dua aksi | 2 |
| Roda dan tombol tambahan mouse | Roda volume, forward/back seek pendek; dapat ditetapkan ulang | Scroll volume dan tombol tambahan seek pendek; editor pada Tahap 3 | 2 |
| Pintasan dan pencarian aksi | Default untuk sebagian aksi, editor shortcut, pencarian aksi | Aksi lokal dan shortcut dasar di Tahap 1; set lanjutan Tahap 2; editor, konflik binding dan pencarian Tahap 3 | 3 |
| Pembuka file/folder dan drag-and-drop | Dialog file/folder, drop ganti/tambah playlist atau muat subtitle, multi-file dari CLI | Pakai grid sebagai pintu utama; dialog, drop dan beberapa file CLI pada Tahap 3 | 3 |
| Playlist otomatis dan navigasi | Ambil file satu folder, sebelumnya/berikutnya dan penanda aktif | Snapshot video dari sumber grid aktif; fallback satu folder untuk file yang dibuka di luar grid | 2 |
| Panel playlist | Bisa di kiri/kanan, buka lewat hover, P atau tombol; overlay atau menggeser video | Panel via tombol/P; posisi, hover tepi dan mode overlay/dorong pada Tahap 3 | 2 |
| Tampilan playlist | Judul, durasi, indikator resume, layout dengan thumbnail dan opsi tampilan | Judul dan durasi dasar; thumbnail, indikator resume, nomor serta ukuran teks Tahap 3 | 2 |
| Pengelolaan isi playlist | Tambah/hapus, multi-select, pilih semua/balik seleksi, drag reorder, pencarian/filter, sort dan group berdasarkan metadata, termasuk arah asc/desc | Pencarian, hapus, tambah dan reorder lokal; multi-select dan sort/group lanjutan Tahap 3 | 2 |
| Aksi pada baris playlist | Buka lokasi, rename, salin nama, Trash, gulir ke item aktif, buka URL di browser, MediaInfo/Hana bila tersedia | Pakai operasi pustaka untuk file lokal; aksi eksternal bersyarat pada Tahap 3 | 2 |
| Playlist bertab dan tersimpan | Banyak tab, pulihkan playlist dan tab aktif, lazy load, klik tengah menutup tab | Persistensi dan pemuatan sesuai tab aktif, plus tutup via klik tengah | 3 |
| Impor/ekspor playlist | M3U dan judul/durasi Extended M3U, serta pembukaan playlist | Baca/tulis M3U/M3U8, path relatif dan URL; verifikasi round-trip judul/durasi | 3 |
| Recent dan file terakhir | Daftar file/URL terakhir, aksi buka terakhir, batas jumlah dan hapus riwayat | Simpan riwayat file terbatas, buka terakhir; URL dan batas yang dapat diatur pada Tahap 3 | 2 |
| Cache metadata dan pengelolaan data | Cache metadata SQLite, segarkan dari menu playlist dan opsi bersihkan tabel | Cache terbatas dengan refresh dan penghapusan data khusus playback/recent | 3 |
| URL langsung dan yt-dlp | Streaming URL dan playlist YouTube melalui helper serta pilihan format streaming | Dialog URL untuk HTTP dan HTTPS langsung. Integrasi helper dan playlist URL menjadi pekerjaan lanjutan | 3 |
| Metadata URL dan buffering | Batch judul/durasi dan penanda bagian seek yang tersedia untuk YouTube | Antrean ekstraksi terbatas dan indikator cache/seekable range dari mpv | 3 |
| Hardware decoding | Pilihan mode decoding dengan default auto pada konfigurasi Haruna | Mode software Tahap 1, pilihan auto/copy dengan fallback dan indikator decoder pada Tahap 3 | 3 |
| Perintah mpv kustom | Perintah startup dan pintasan untuk properti, konfigurasi, skrip pengguna dan pesan skrip | Editor perintah eksplisit dengan parameter yang diteruskan ke mpv dan umpan balik error | 3 |
| Jendela dan tampilan | Tema, menubar/top toolbar, footer mengambang atau tetap, opsi toolbar playlist, resize sesuai video, simpan geometri dan preferensi startup | Tema sistem/terang/gelap Adwaita, toggle kontrol, ukuran/jendela terakhir dan opsi startup | 3 |
| Menu dan bantuan UI | Menu konteks, hamburger, global menu pada desktop yang cocok, bantuan/About dan explanatory tooltips dengan override Alt | Menu aksi jendela, halaman About dan tooltip yang dapat diatur | 3 |
| Integrasi desktop | MPRIS, metadata/cover audio, loop/shuffle, inhibit saat playback, taskbar progress opsional | MPRIS via D-Bus, cover bila tersedia dan inhibisi selama playback; progres jika lingkungan desktop mendukung | 3 |
| Jeda saat diminimalkan | Opsi pause dan pemulihan state sebelumnya | Gunakan state toplevel untuk pause dan pulihkan state sebelum minimisasi | 3 |
| Preferensi sesi | Mode satu instans, opsi buka file sebelumnya, mulai memutar saat resume dan interval penyimpanan | Gunakan single-instance GTK yang sudah ada, tambah preferensi resume/startup dan interval simpan | 3 |
| Diagnostik | Halaman debug menampilkan lokasi konfigurasi dan membuka file konfigurasi | Panel diagnostik untuk versi libmpv, renderer dan lokasi konfigurasi aplikasi | 3 |
| Dukungan media audio | Pemutaran audio dan cover internal/eksternal dan cover default | Tambah jalur pembuka dan tampilan cover di player; audio tidak masuk grid video Tahap 1 | 3 |

Cakupan mengacu pada Haruna 1.9.1. Halaman fitur lama masih mencantumkan playlist compact, tetapi mode itu dihapus pada 1.9.0. Saat GitLab mengembalikan HTTP 403, sumber aksi diperiksa melalui mirror KDE. [Situs fitur](https://haruna.kde.org/) · [Halaman aplikasi dan changelog KDE](https://apps.kde.org/haruna/) · [Rilis 1.9/1.9.1](https://haruna.kde.org/blog/haruna-1.9/) · [Panduan perintah kustom](https://haruna.kde.org/blog/2024-05-21-interacting-with-mpv/) · [Aksi 1.9.1](https://github.com/KDE/haruna/blob/v1.9.1/src/models/actionsmodel.cpp) · [Pengaturan Haruna](https://github.com/KDE/haruna/tree/master/src/settings) · [Menu subtitle](https://raw.githubusercontent.com/KDE/haruna/master/src/qml/Menus/SubtitlesMenu.qml) · [Playlist](https://github.com/KDE/haruna/blob/master/src/playlist/Playlist.qml) · [Integrasi MediaInfo](https://bugs.kde.org/show_bug.cgi?id=518165)

## Streaming dan batas penggunaan memori

- **Buka URL Video** (`Ctrl+Shift+O`) membuka tautan HTTP atau HTTPS langsung, termasuk MP4 dan HLS. Seek mengikuti kemampuan stream. Posisi tersimpan, riwayat pemutaran, dan cache preview timeline berlaku untuk file lokal. Evaluasi `yt-dlp` terpisah untuk tautan ke halaman video.
- **Buffer pemutaran.** libmpv memakai batas 48 MiB untuk paket ke depan dan 12 MiB untuk paket ke belakang, dengan target cache jaringan 12 detik. Batas ini berlaku untuk paket demuxer. Decoder dan renderer memiliki alokasi sendiri. [Dokumentasi opsi mpv](https://github.com/mpv-player/mpv/blob/v0.37.0/DOCS/man/options.rst)
- **Preview timeline.** Cache RAM menyimpan maksimal 12 cuplikan berukuran hingga 160 × 90 piksel. Pembersihan di latar belakang menyisakan hingga 1.024 JPEG terbaru setiap putaran. Pemutar membatasi thread decoder dan filter FFmpeg untuk cuplikan awal maupun pembaruan cuplikan.
- **Galeri.** Thumbnail dan metadata berbagi dua slot kerja. Pekerjaan yang masih menunggu dibuang saat tile berganti. Cache memakai path, ukuran, dan waktu modifikasi file dalam nanodetik. Thumbnail baru berukuran maksimal 256 × 256 piksel dengan rasio aspek sumber.

## Lampiran pintasan default Haruna 1.9.1

Untuk pintasan yang aktif di Media Manager, lihat [panduan player](PANDUAN.md#player-video).

| Kelompok | Tombol default Haruna |
| --- | --- |
| Playback | `Space` play/pause; `F5` mulai ulang; tombol media `Stop` berhenti; `.` / `,` frame maju/mundur; `Shift+.` / `Shift+,` media berikut/sebelumnya |
| Seek dan chapter | `←` / `→` seek pendek; `Shift+←` / `Shift+→` sedang; `↓` / `↑` besar; `Page Down` / `Page Up` chapter sebelumnya/berikutnya; `Ctrl+Shift+P` posisi tersimpan |
| Volume dan audio | `9` / `0` tambah/kurangi volume; `M` mute; `Shift+3` / `Shift+2` track audio berikut/sebelumnya |
| Subtitle | `Alt+S` muat eksternal; `Ctrl+S` toggle; `J` / `Shift+J` track berikut/sebelumnya; `Ctrl+→` / `Ctrl+←` cue berikut/sebelumnya; `Z` / `Shift+Z` tampil lebih awal/lambat; `R` / `Shift+R` naik/turun; `Ctrl+Z` / `Ctrl+X` perbesar/perkecil; `Ctrl+P` transcript |
| Kecepatan, loop dan tangkap | `]` / `[` tambah/kurangi speed; `Backspace` reset speed; `L` A–B loop; `S` screenshot |
| Fullscreen dan panel | `F` toggle fullscreen; `Escape` keluar fullscreen; `P` playlist; `Ctrl+M` menubar; `Ctrl+H` toolbar; `Menu` menu konteks |
| Gambar | `D` deinterlace; `Ctrl+Alt+panah` pan; `Ctrl+R` / `Ctrl+E` putar CW/CCW; `Ctrl++` / `Ctrl+-` / `Ctrl+0` zoom masuk/keluar/reset |
| Warna | `1` / `2` / `Ctrl+1` kontras; `3` / `4` / `Ctrl+3` brightness; `5` / `6` / `Ctrl+5` gamma; `7` / `8` / `Ctrl+7` saturation (naik/turun/reset) |
| File dan aplikasi | `Ctrl+O` file; `Ctrl+Alt+O` folder; `Ctrl+Shift+O` URL; `Ctrl+Shift+L` file terakhir; `Ctrl+Q` keluar |
| Pengaturan dan bantuan | `Ctrl+Shift+,` Settings; `Ctrl+Alt+,` pengaturan shortcut; Ctrl + backtick cari aksi; `F1` About; `Ctrl+Shift+F1` lapor bug; `$` sponsor |

Default mouse pada video berasal dari skema pengaturan. Klik tengah tunggal mute dan klik tengah ganda membuka pengaturan. Klik kanan tunggal membuka menu. Roda atas/bawah mengubah volume. Tombol forward/back melakukan seek pendek. Klik ganda kanan/forward/back belum diberi aksi. Dalam aplikasi ini, ↑/↓ dipakai untuk volume pada Tahap 1 sesuai rancangan dasar. Saat editor hadir, sediakan preset Haruna yang memakai ↑/↓ untuk seek besar dan 9/0 untuk volume. [Aksi default 1.9.1](https://github.com/KDE/haruna/blob/v1.9.1/src/models/actionsmodel.cpp) · [Skema default mouse](https://github.com/KDE/haruna/blob/master/src/settings/mousesettings.kcfg)
