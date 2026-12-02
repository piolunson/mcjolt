# mcjolt

Narzędzie (Rust) do pracy z modami Minecrafta **po stronie JVM**: podgląd zawartości
JAR-a, remapping przestrzeni nazw („konwersja" moda) i ładowanie agenta JVMTI do
działającego procesu gry. Jest wersja CLI (`mcjolt.exe`) i okienko (`mcjolt-gui.exe`).

Tło techniczne i uzasadnienie wyborów: [`docs/RESEARCH.md`](docs/RESEARCH.md).

## Co potrafi

```
mcjolt inspect <mod.jar>
mcjolt remap <in.jar> --mappings <map.tiny> --to <namespace> -o <out.jar>
mcjolt inject --pid <pid> --lib <agent> [--jcmd <ścieżka do jcmd>]
mcjolt agent-path
```

- **inspect** — liczba klas, natives (`.dll`/`.so`/`.dylib`), `fabric.mod.json`
  (id/nazwa/wersja/mixins), configi mixinów, access widenery, obecność `mods.toml`.
- **remap** — czyta mapowania **Tiny v2**, przepisuje nazwy klas w constant pool
  (nazwy klas, deskryptory, sygnatury) i nazwy wpisów `.class` w JAR-ze. Literały
  (`CONSTANT_String`) zostają nietknięte; jeśli `javac` współdzielił wpis UTF8 między
  nazwą klasy a literałem, wpis jest klonowany, żeby oba warunki były spełnione.
- **inject** — ładuje bibliotekę agenta do **działającej** JVM przez
  `jcmd <pid> JVMTI.agent_load <abs path>`. Żadnego `CreateRemoteThread`,
  `WriteProcessMemory` ani hookowania — tylko mechanizm, który JVM sam wystawia.
- **agent-path** — wypisuje ścieżkę `mcjolt_agent.dll` (szuka obok exe i w `target/`,
  można nadpisać zmienną `MCJOLT_AGENT`).

Agent (`crates/mcjolt-agent`, `cdylib`, zero zależności) implementuje `Agent_OnAttach`
i `Agent_OnLoad`: ustawia property systemową `mcjolt.agent` i dopisuje log do
`%TEMP%\mcjolt-agent.log` (albo `MCJOLT_LOG`). Opcje podane po ścieżce biblioteki
stają się wartością property, np.
`jcmd <pid> JVMTI.agent_load C:\...\mcjolt_agent.dll hello` → `mcjolt.agent=hello`.

## Okienko (`mcjolt-gui.exe`)

Dwuklik na `mcjolt-gui.exe` — bez terminala i bez wpisywania komend:

1. **Przeglądaj…** przy „Jar wejściowy” → wybierz moda,
2. **Przeglądaj…** przy „Mapowania” → wybierz plik `.tiny` (lista namespace'ów czyta się
   z nagłówka, więc nie trzeba ich znać),
3. namespace docelowy wybiera się z listy (domyślnie ostatni, np. `named`),
4. **Konwertuj** — wynik leci do `mod-namespace.jar` obok wejściowego (można zmienić
   przyciskiem „Zapisz jako…”), a log zostaje w okienku.

Na dole okna jest też PID + **Wstrzyknij agent** — to samo co `mcjolt inject`, szuka
`mcjolt_agent.dll` obok exe (albo `MCJOLT_AGENT`). Okienko to czysty Win32 bez żadnych
crate'ów GUI, więc buduje się tym samym toolchainem co CLI.

Sam `mcjolt.exe` uruchomiony bez argumentów wypisuje pomoc i czeka na Enter zamiast
zamykać okno po pół sekundy.

## Budowanie

Projekt ma toolchain Rust **lokalnie** w `.toolchain/` (katalog jest w `.gitignore`),
więc nie wymaga globalnego `cargo`:

```bash
export CARGO_HOME="$(pwd -W)/.toolchain/cargo"
export RUSTUP_HOME="$(pwd -W)/.toolchain/rustup"
export PATH="$PWD/.toolchain/cargo/bin:$PATH"

cargo build --release
```

Wynik: `target/release/mcjolt.exe`, `target/release/mcjolt-gui.exe` i
`target/release/mcjolt_agent.dll`.
Docelowy host: `x86_64-pc-windows-gnu` (linker: MinGW gcc).

Gotowe binarki z ostatniego builda leżą też w [`dist/`](dist/): `mcjolt.exe`,
`mcjolt-gui.exe` i `mcjolt_agent.dll` (DLL musi leżeć obok exe albo wskazać ją zmienną
`MCJOLT_AGENT`).

## Użycie

```bash
# 1. Co jest w modzie?
./target/release/mcjolt.exe inspect mods/example-mod.jar

# 2. Remap z intermediary na Yarn
./target/release/mcjolt.exe remap example-mod.jar \
    --mappings mappings.tiny --to named -o example-mod-named.jar

# 3. Podłącz agenta do działającej gry (PID z menedżera zadań / jps)
./target/release/mcjolt.exe agent-path
./target/release/mcjolt.exe inject --pid 12345 --lib target/release/mcjolt_agent.dll
#    ... albo bez mcjolt:
jcmd 12345 JVMTI.agent_load C:\abs\path\mcjolt_agent.dll
```

Agent musi mieć tę samą architekturę co JVM (64-bitowa JVM → 64-bitowa DLL), a `jcmd`
powinien pochodzić z tego samego JDK co gra (Minecraft 1.20.5+ = Java 21).

## Ograniczenia

- Remapping obejmuje pliki `.class` i nazwy wpisów ZIP. **Nie** przepisuje
  `fabric.mod.json`, `*.mixins.json` ani `*.accesswidener` — te wymagają mapowań metod
  i pól, nie tylko klas.
- **Brak konwersji Fabric ↔ Forge/NeoForge.** To różne API i cykle życia; to port,
  nie automatyczna konwersja.
- Zmiana nazw klas na dłuższe jest obsługiwana (pula jest przebudowywana), ale
  wpis UTF8 powyżej 65535 bajtów jest błędem — w praktyce nieosiągalne.
- Agent nie jest odpinany: JVMTI nie ma „unload", a `Agent_OnUnload` woła się tylko
  przy zamykaniu JVM.

## Weryfikacja (co zostało sprawdzone)

Uruchomione lokalnie na JDK 21 (Adoptium) przez `tmp/verify.sh`:

- `jcmd <pid> JVMTI.agent_load target/release/mcjolt_agent.dll` na żywej JVM →
  `return code: 0`, w logu `Agent_OnAttach`, a gra raportuje `mcjolt.agent=attached`.
- `inspect` na syntetycznym modzie (2 klasy + `fabric.mod.json` + mixin config).
- `remap` z Tiny v2: klasa `net/minecraft/class_123` → `net/minecraft/BlockBreaker`,
  deskryptory pól/metod → `Lnet/minecraft/Block;`, a literał
  `"net/minecraft/class_123"` pozostał niezmieniony; przemapowana klasa uruchamia się
  (`class=net.minecraft.BlockBreaker`, `fieldType=net.minecraft.Block`, `value=7`).

Nie testowano na prawdziwej instancji Minecrafta ani na prawdziwych mapowaniach
Yarn/intermediary — tylko na syntetycznym JAR-ze i JDK 21.
