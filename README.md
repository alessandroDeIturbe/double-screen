# double-screen

Usa un secondo computer come schermo esteso, in rete locale. Un computer fa da **host**: crea un monitor virtuale e ne trasmette il video, cifrato, in H.264. L'altro fa da **client**: mostra quel video a schermo intero. Il client è solo un display: non invia mouse né tastiera all'host.

- **Host Windows**: crea un monitor virtuale con [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver).
- **Host macOS**: crea un display virtuale con CGVirtualDisplay (API privata di macOS).
- **Client**: Windows o macOS, qualsiasi combinazione.
- La risoluzione del monitor virtuale diventa **uguale a quella dello schermo del client**, qualunque sia, così il video si vede 1:1.
- Il cursore dell'host viene disegnato dal client, quindi resta fluido.
- Host e client tengono acceso lo schermo finché sono in esecuzione.

## Uso rapido (GUI)

1. Apri `double-screen.exe` (Windows) o `Double Screen.app` (macOS) su entrambi i computer.
2. Sul computer che ospita il monitor scegli **Host** e premi **Avvia**: viene mostrato il PIN (6 cifre).
3. Sull'altro computer scegli **Client**, inserisci l'indirizzo dell'host (`IP:7878`) e il PIN, poi **Connetti**.
4. Sposta il puntatore sul monitor virtuale: è uno schermo esteso, quindi si raggiunge uscendo dal bordo dello schermo principale. La posizione si cambia dalle impostazioni di sistema (Schermi su macOS, Impostazioni schermo su Windows).

Il client va a schermo intero; F11 entra ed esce. "Cambia ruolo" riporta alla scelta iniziale. Ruolo e indirizzi recenti sono salvati in `~/.config/double-screen.conf` (Windows: `%APPDATA%\double-screen.conf`).

La porta TCP **7878** dell'host deve essere raggiungibile dal client.

## Prima volta

**Windows (host)**
- Serve il Virtual Display Driver in `C:\VirtualDisplayDriver`. Dalla GUI scegli il ruolo host e segui la procedura guidata di installazione (oppure `double-screen setup --role host`). Windows chiede l'autorizzazione (UAC).
- A ogni sessione l'host attiva il monitor virtuale e lo disattiva alla fine: Windows mostra la richiesta di autorizzazione all'avvio e alla chiusura. Quando non sei in sessione il monitor non esiste.
- Se la risoluzione del client non è tra quelle del driver (tolleranza 16x64 px), il driver viene ricaricato e il monitor lampeggia per qualche secondo.

**macOS (host)**
- Alla prima cattura macOS chiede il permesso **Registrazione schermo** per l'app (o per il terminale, se lanci da lì). Vai in Impostazioni di Sistema > Privacy e sicurezza.
- Per leggere la posizione del puntatore può servire **Accessibilità**. Se manca, l'host stampa "cursore non leggibile" e il client non mostra il cursore.
- Il display virtuale resta visibile per una trentina di secondi dopo la fine della sessione, poi macOS lo toglie.

**macOS (client)**
- Un'app non notarizzata si apre la prima volta con clic destro > **Apri**.

## Pacchetti pronti

Gli script producono i file da distribuire in `dist/`:

```powershell
# Windows, da PowerShell (non Git Bash)
.\scripts\package-windows.ps1     # -> dist\double-screen-windows.zip
```

```sh
# macOS
sh scripts/package-mac.sh         # -> dist/Double Screen.app e dist/double-screen-macos.zip
```

L'app per Mac è firmata ad-hoc e nativa del Mac su cui viene compilata (Apple Silicon o Intel).

## Da riga di comando

Il binario senza argomenti apre la GUI. Con un sottocomando si usa da terminale:

```sh
# host: crea il monitor virtuale e trasmette
double-screen host --pin 123456 [--stats] [--addr 0.0.0.0:7878] [--monitor ID] [--list]

# client: si collega e mostra il video
double-screen client 192.168.1.10:7878 --pin 123456

# procedura guidata di installazione delle dipendenze
double-screen setup --role host|client [--yes] [--dry-run]
```

- `--pin` deve essere di 6 cifre; se manca l'host ne genera uno e lo stampa.
- `--stats` stampa ogni secondo fps, ms di codifica e kbit/s.
- `--list` elenca i monitor; `--monitor ID` condivide un monitor esistente invece di crearne uno virtuale.
- La riga di comando, dopo un handshake fallito (PIN sbagliato), torna in ascolto.

## Compilare

Servono Rust, un compilatore C/C++ e NASM (per il codec H.264).

```sh
cargo build --release     # binario in target/release/double-screen
cargo test --release
```

- **Windows**: usa PowerShell con la toolchain MSVC (Visual Studio Build Tools) e NASM nel PATH. Git Bash nasconde `link.exe`.
- **macOS**: `brew install nasm`; Xcode Command Line Tools.

## Sicurezza

- Il collegamento usa Noise (`NNpsk0`) con una chiave derivata dal PIN, e tutto il traffico è cifrato.
- Il PIN è di 6 cifre: chi intercetta un handshake può provarle offline. **Usa il programma solo su reti locali di cui ti fidi.** Un segreto più lungo o uno scambio PAKE sono previsti come sviluppo futuro.
- L'host accetta un solo client alla volta; dopo un handshake fallito attende un secondo prima di riaccettare.

## Sviluppi futuri

- Miglioramento delle prestazioni: latenza, fluidità e uso di CPU/banda (cattura, codifica e rendering).
- Autenticazione più forte: segreto più lungo o scambio PAKE al posto del PIN a 6 cifre.

## Limiti noti

- Su macOS il display virtuale si posiziona dove decide il sistema; regolalo dalle impostazioni.
- L'host macOS usa un'API privata di CoreGraphics: può smettere di funzionare con versioni future del sistema.
- Linux non è supportato come host.
