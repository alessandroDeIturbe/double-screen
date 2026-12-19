# double-screen

Usa un secondo computer come schermo esteso. L'host (Windows) crea un monitor virtuale e lo trasmette in H.264 cifrato; il client (macOS) lo mostra a schermo intero. Il client è solo display: non invia né tastiera né mouse.

La risoluzione del monitor virtuale si adatta da sola a quella dello schermo del client.

## Requisiti

- Host: Windows 10/11, toolchain Rust MSVC, NASM, [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) installato in `C:\VirtualDisplayDriver`.
- Client: macOS, toolchain Rust, NASM (`brew install nasm`).
- I due computer devono raggiungersi in rete sulla porta TCP 7878.

## Compilare

```powershell
# Windows: usare PowerShell (non Git Bash, che nasconde link.exe)
cargo build --release
```

```sh
# macOS
cargo build --release
```

Il binario è in `target/release/double-screen` (`.exe` su Windows).

## Avviare

1. Sul PC Windows (host), da PowerShell nella cartella del progetto:

```powershell
.\target\release\double-screen.exe host --pin 123456
```

Opzioni utili: `--stats` (fps, ms di encode, kbit/s ogni secondo), `--list` (elenca i monitor), `--monitor ID` (condivide un monitor esistente invece di adattare quello virtuale), `--addr 0.0.0.0:7878`. Senza `--pin` ne viene generato uno a 6 cifre e stampato.

2. Sul Mac (client), indicando l'IP del PC Windows:

```sh
./target/release/double-screen client 10.21.1.13:7878 --pin 123456
```

La finestra si apre a schermo intero (F11 per uscire/entrare). Il PIN deve essere identico sui due lati.

## Procedura guidata

```sh
double-screen setup --role host      # oppure --role client
double-screen setup --dry-run        # mostra il piano senza installare nulla
```

## Note

- L'host accetta un solo client alla volta; per riconnettere, riavviare l'host.
- Se la risoluzione richiesta non è tra quelle del driver (tolleranza 16x64 px), il driver viene ricaricato: può comparire un breve lampeggio.
- Host e client tengono lo schermo acceso finché sono in esecuzione.
