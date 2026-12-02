# mcjolt

Narzędzie (Rust) do pracy z modami Minecrafta **po stronie JVM**: podgląd zawartości
JAR-a, dwa konwertery (jar → natywna DLL oraz remapping przestrzeni nazw Tiny v2)
i ładowanie agenta JVMTI do działającego procesu gry. Jest wersja CLI (`mcjolt.exe`)
i okienko (`mcjolt-gui.exe`, interfejs po angielsku) z oboma konwerterami naraz.

Tło techniczne i uzasadnienie wyborów: [`docs/RESEARCH.md`](docs/RESEARCH.md).

## Co potrafi

```
mcjolt inspect <mod.jar>
mcjolt pack <mod.jar> -o <mod.dll> [--host <stub.dll>]
mcjolt remap <in.jar> --mappings <map.tiny> --to <namespace> -o <out.jar>
mcjolt java
mcjolt jvms
mcjolt inject [--pid <pid>] [--lib <agent>] [--mods <mod.jar> ...]
              [--mods-dir <folder>] [--jcmd <jcmd>]
mcjolt agent-path
```

- **pack** (albo `jar2dll`) — zapisuje JAR jako **natywna 64-bitowa DLL**: kopiuje stub
  `mcjolt_payload_host.dll`, dokleja bajty JAR-a, nazwę pliku i 24-bajtowe stopkę
  (`abi`, `jar_len`, `name_len`, `"MCJOLTD1"`). DLL eksportuje `mcjolt_abi_version`,
  `mcjolt_has_payload`, `mcjolt_payload_size`, `mcjolt_payload_ptr`,
  `mcjolt_payload_name`, `mcjolt_extract_wide(path)` i `mcjolt_extract_beside` —
  dowolny host przez `LoadLibrary` + `GetProcAddress` może odczytać JAR albo zapisać
  go z powrotem na dysk. To **kontener**, nie JVM: sama DLL nie uruchomi moda.
- **inspect** — liczba klas, natives (`.dll`/`.so`/`.dylib`), `fabric.mod.json`
  (id/nazwa/wersja/mixins), configi mixinów, access widenery, obecność `mods.toml`.
- **remap** — czyta mapowania **Tiny v2**, przepisuje nazwy klas w constant pool
  (nazwy klas, deskryptory, sygnatury) i nazwy wpisów `.class` w JAR-ze. Literały
  (`CONSTANT_String`) zostają nietknięte; jeśli `javac` współdzielił wpis UTF8 między
  nazwą klasy a literałem, wpis jest klonowany, żeby oba warunki były spełnione.
- **java** / **jvms** — lista JDK-ów znalezionych na komputerze (najnowszy pierwszy,
  z `java`/`jcmd`/`jps`) i lista działających procesów Javy (`jps -l`, a gdy go nie ma
  — `tasklist`). To z nich `inject` wybiera, gdy nie podasz `--pid`.
- **inject** — ładuje bibliotekę agenta do **działającej** JVM przez
  `jcmd <pid> JVMTI.agent_load <abs path>`. Żadnego `CreateRemoteThread`,
  `WriteProcessMemory` ani hookowania — tylko mechanizm, który JVM sam wystawia.
  Bez `--pid` bierze jedyny proces Javy, a przy kilku — ten, który wygląda na grę
  (`KnotClient`, `net.minecraft`, Forge…) przed launchererem (PrismLauncher, MultiMC).
  Bez `--jcmd` próbuje kolejno wszystkie znalezione `jcmd` (gra nie musi chodzić na
  najnowszym JDK-u). `--mods a.jar b.jar` kopiuje mody do folderu `mods` instancji:
  `<--gameDir z linii komend procesu>/mods`, a gdy go nie ma —
  `%APPDATA%\\.minecraft\\mods`. `--mods-dir` wskazuje folder wprost.
- **agent-path** — wypisuje ścieżkę `mcjolt_agent.dll` (szuka obok exe, w `dist/`
  i w `target/`, można nadpisać zmienną `MCJOLT_AGENT`).

Agent (`crates/mcjolt-agent`, `cdylib`, zero zależności) implementuje `Agent_OnAttach`
i `Agent_OnLoad`: ustawia property systemową `mcjolt.agent` i dopisuje log do
`%TEMP%\mcjolt-agent.log` (albo `MCJOLT_LOG`). Opcje podane po ścieżce biblioteki
stają się wartością property, np.
`jcmd <pid> JVMTI.agent_load C:\...\mcjolt_agent.dll hello` → `mcjolt.agent=hello`.

## Okienko (`mcjolt-gui.exe`)

Dwuklik — bez terminala i bez wpisywania komend. Interfejs jest po angielsku, a oba
konwertery są widoczne naraz, obok siebie:

**1. Jar → DLL**

1. **Browse…** przy „Mod jar (.jar)” → wybierz moda,
2. ścieżka DLL podpowiada się sama (`mod.dll` obok wejściowego, **Save as…** zmienia),
3. **Build DLL** — wynik i rozmiary lecą do logu na dole.

**2. Remap namespaces (Tiny v2)**

1. **Browse…** przy „Mod jar” → wybierz moda,
2. **Browse…** przy „Mappings (.tiny)” → lista namespace'ów czyta się z nagłówka pliku,
   więc nie trzeba ich znać,
3. namespace wybierasz z listy (domyślnie ostatni, np. `named`),
4. **Remap jar** — wynik to `mod-namespace.jar` obok wejściowego (**Save as…** zmienia).

**3. Inject into the running game** (pełna szerokość, pod logiem)

1. **Java** i **Process** wypełniają się same przy starcie okna (i po **Refresh**):
   lista JDK-ów z `jcmd` oraz lista działających JVM-ów z PID-em i klasą główną;
   jeśli któraś wygląda na grę, jest wybrana od razu. Nie trzeba wpisywać PID-u.
2. **Agent DLL** — domyślnie `mcjolt_agent.dll` znaleziony obok exe; **Browse…**
   pozwala wskazać dowolną bibliotekę (dowolny agent JVMTI).
3. **Mods folder** — uzupełnia się z `--gameDir` wybranego procesu, można wskazać
   inny przyciskiem (prawdziwy wybór folderu, nie pliku).
4. **Add jars…** — jeden dialog z wielokrotnym wyborem: Sodium + Mod Menu +
   Fabric API naraz (Ctrl/Shift). Lista pokazuje, co zostanie wstrzyknięte.
5. **Inject mods** — kopiuje jar-y do folderu `mods` i w logu pokazuje, co to za
   mod (`fabric.mod.json`: id, wersja, loader). **Attach agent** — ładuje wybraną
   DLL do wybranego procesu przez `jcmd JVMTI.agent_load`.

Fabric/Forge czytają folder `mods` przy starcie, więc po „Inject mods” grę trzeba
zrestartować — to jedyna droga, żeby mody takie jak Sodium czy Fabric API naprawdę
działały (loader aplikuje ich mixiny w trakcie ładowania klas, czego nie da się
zrobić w już uruchomionej JVM).

Okienko to czysty Win32 bez żadnych crate'ów GUI, więc buduje się tym samym
toolchainem co CLI; ma biały blat, własne fonty Segoe UI i sekcje w ramkach, żeby
dało się czytać bez lupy.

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

Wynik: `target/release/mcjolt.exe`, `target/release/mcjolt-gui.exe`,
`target/release/mcjolt_payload_host.dll` i `target/release/mcjolt_agent.dll`.
Docelowy host: `x86_64-pc-windows-gnu` (linker: MinGW gcc).

Gotowe binarki z ostatniego builda leżą też w [`dist/`](dist/): `mcjolt.exe`,
`mcjolt-gui.exe`, `mcjolt_payload_host.dll` (stub dla jar → DLL) i `mcjolt_agent.dll`.
Wszystkie DLL muszą leżeć obok exe; inaczej wskaż je zmiennymi `MCJOLT_HOST`
i `MCJOLT_AGENT`.

## Użycie

```bash
# 1. Co jest w modzie?
./target/release/mcjolt.exe inspect mods/example-mod.jar

# 2. Jar jako natywna DLL (kontener z eksportami mcjolt_*)
./target/release/mcjolt.exe pack example-mod.jar -o example-mod.dll

# 3. Remap z intermediary na Yarn
./target/release/mcjolt.exe remap example-mod.jar \
    --mappings mappings.tiny --to named -o example-mod-named.jar

# 4. Co tu w ogóle chodzi? (JDK-i i procesy Javy)
./target/release/mcjolt.exe java
./target/release/mcjolt.exe jvms

# 5. Podłącz agenta — bez PID-u: sam znajdzie grę i pasujący jcmd
./target/release/mcjolt.exe inject

# 6. Wrzuć mody do folderu mods instancji (gameDir z linii komend procesu)
./target/release/mcjolt.exe inject --mods sodium.jar modmenu.jar fabric-api.jar

#    ... albo wprost, bez mcjolt:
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
- „Inject mods” to **instalacja do folderu `mods`** instancji (plus opcjonalne
  podłączenie agenta), nie ładowanie moda do już działającej gry: mody Fabric
  potrzebują loadera i jego mixinów przy starcie. Po wstrzyknięciu restart gry.
- Folder `mods` jest czytany z `--gameDir` procesu; gdy gra go nie podaje, używany
  jest `%APPDATA%\\.minecraft\\mods` (wtedy lepiej wskazać folder ręcznie).
- `pack` daje DLL-**kontener**: JAR siedzi w niej jako dane i wychodzi przez
  `mcjolt_extract_*`. To jeszcze nie translacja Javy na kod natywny — mod nadal
  potrzebuje JVM (i loadera, np. Fabric), żeby się uruchomić.

## Weryfikacja (co zostało sprawdzone)

Uruchomione lokalnie na JDK 21 (Adoptium) przez `tmp/verify.sh`:

- `jcmd <pid> JVMTI.agent_load target/release/mcjolt_agent.dll` na żywej JVM →
  `return code: 0`, w logu `Agent_OnAttach`, a gra raportuje `mcjolt.agent=attached`.
- `inspect` na syntetycznym modzie (2 klasy + `fabric.mod.json` + mixin config).
- `remap` z Tiny v2: klasa `net/minecraft/class_123` → `net/minecraft/BlockBreaker`,
  deskryptory pól/metod → `Lnet/minecraft/Block;`, a literał
  `"net/minecraft/class_123"` pozostał niezmieniony; przemapowana klasa uruchamia się
  (`class=net.minecraft.BlockBreaker`, `fieldType=net.minecraft.Block`, `value=7`).

Dodatkowo dla jar → DLL (`tmp/check-dll.ps1`, P/Invoke): `mcjolt pack` na syntetycznym
modzie dał 254141-bajtową DLL; `LoadLibraryW` + `GetProcAddress` zwróciły
`ABI=1`, `HAS_PAYLOAD=1`, `SIZE=2202`, `NAME=testmod.jar`, a
`mcjolt_extract_wide` zapisał JAR identyczny z wejściowym (ten sam SHA-256).

Injector (nowe): na JDK 21, przy działających równocześnie PrismLauncherze i procesie
z klasą `net.minecraft.client.main.Main --gameDir …`:

- `mcjolt java` znalazł trzy JDK-i (21.0.12, 17.0.19, 17.0.18), `mcjolt jvms`
  wypisał cztery procesy Javy i oznaczył grę.
- `mcjolt inject` **bez `--pid` i bez `--jcmd`** wybrał proces gry (a nie launcher),
  sam wziął `jcmd` z JDK 21 i dostał `return code: 0`; gra wypisała
  `mcjolt.agent=attached`.
- `mcjolt inject --mods tmp/testmod.jar` wyliczył `<--gameDir>/mods`, skopiował jar
  i odczytał z niego `mcjolt-testmod 1.0.0, fabric`.
- `dist/mcjolt.exe pack` znajduje `mcjolt_payload_host.dll` leżący obok exe.

Okienko (`mcjolt-gui.exe`) uruchamia się i żyje (5 s, brak crasha), ale **nie było
klikane** — układ nowej sekcji Inject i działanie przycisków nie są sprawdzone
wzrokowo. Nie testowano też na prawdziwej instancji Minecrafta ani na prawdziwych
mapowaniach Yarn/intermediary — tylko na syntetycznym JAR-ze i JDK 21.
