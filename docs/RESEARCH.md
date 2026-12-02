# Research: wstrzykiwanie DLL-i do Javy / Minecrafta i „konwersja" modów

Dokument opisuje, jak naprawdę działa ładowanie kodu natywnego do JVM, którą drogę
wybiera `mcjolt` i dlaczego, oraz co technicznie znaczy „przekonwertować moda".

---

## 0. TL;DR

1. JVM ma **własny, legalny mechanizm** ładowania bibliotek natywnych do działającego
   procesu: JVMTI + mechanizm attach. `jcmd <pid> JVMTI.agent_load <plik.dll>` woła
   w procesie gry `Agent_OnAttach(JavaVM*, char* options, void*)`.
2. Klasyczne wstrzykiwanie DLL „po windowsowemu" (`OpenProcess` → `VirtualAllocEx` →
   `WriteProcessMemory` → `CreateRemoteThread(LoadLibraryA)`) **technicznie zadziała**
   w procesie JVM, ale jest to dokładnie sygnatura, którą wykrywa antywirus i anticheat
   (MITRE ATT&CK T1055.001). Nie daje też żadnej kontroli nad klasami, classloaderami
   ani punktami safepoint.
3. „Konwersja modów" w praktyce = **remapping przestrzeni nazw** (obfuscated ↔
   intermediary ↔ Yarn ↔ Mojmap). To da się zautomatyzować, bo nazwy siedzą w
   constant pool plików `.class`. Zamiana Fabric ↔ Forge to przepisanie architektury
   moda i **nie da się jej zautomatyzować**.
4. `mcjolt` implementuje (1) i (3): `inspect`, `remap`, `inject`, `agent-path`.

---

## 1. Warstwa natywna JVM — co wolno, a co nie

- **JNI** to ABI: `JNIEnv*` (tablica wskaźników do funkcji, `JNINativeInterface_`)
  i `JavaVM*` (`JNIInvokeInterface_`). Biblioteka natywna to zwykłe `.dll`/`.so`/`.dylib`
  eksportujące symbole `JNI_OnLoad`, `Java_*` albo — w przypadku agenta — `Agent_OnLoad`
  / `Agent_OnAttach`.
- **`System.load(String)` / `System.loadLibrary(String)`** ładują bibliotekę z wnętrza
  Javy. `loadLibrary` szuka w `java.library.path` (i w katalogu tymczasowym rozpakowanych
  natives). Stąd `UnsatisfiedLinkError`: zła nazwa, zła architektura (32 vs 64 bit),
  brak zależności DLL.
- **Architektura musi się zgadzać**: 64-bitowa JVM przyjmie tylko 64-bitową bibliotekę.
  Dlatego launchety Minecrafta rozpakowują natives LWJGL dla właściwej platformy.
- Kod natywny **nie jest zarządzany przez GC**: wskaźniki do obiektów Javy są ważne
  tylko w obrębie wywołania JNI (lub jako `GlobalRef`), a wątek natywny musi być
  podpięty przez `AttachCurrentThread`.
- **Nie ma „bezpiecznego" hot-swapu**: załadowanej biblioteki nie da się odładować
  (na Windowsie `FreeLibrary` przy żywym kodzie to loteria), a agenta JVMTI nie da się
  odpiąć. Wstrzyknięcie jest więc operacją jednokierunkową.

## 2. Pięć dróg ładowania kodu natywnego

### 2.1 `-agentpath:` / `-agentlib:` (faza startowa)

```
java -agentpath:C:\abs\mcjolt_agent.dll=opcje -jar gra.jar
```

JVM ładuje bibliotekę **przed** uruchomieniem `main` i woła
`Agent_OnLoad(JavaVM*, char* options, void* reserved)`. Wygodne, przewidywalne, ale
wymaga zmiany linii poleceń — czyli modyfikacji profilu w launcherze.

### 2.2 JVMTI attach do działającej JVM (faza dynamiczna)

To jest „wstrzyknięcie do już działającej gry". Mechanizm:

1. Narzędzie (np. `jcmd`) tworzy plik `.attach_pid<pid>` w katalogu tymczasowym i —
   na Windowsie — nazwany pipe `\\.\pipe\windows_attach_pid<pid>`.
2. Wątek **Attach Listener** w docelowej JVM (tworzony leniwie, obsługujący ten pipe)
   odbiera polecenie.
3. Dla `JVMTI.agent_load` JVM ładuje bibliotekę przez `LoadLibrary` **we własnym
   procesie** i woła `Agent_OnAttach(JavaVM*, char* options, void*)`.
4. Kod agenta działa już w procesie gry, w wątku attach listenera, z pełnym dostępem
   do `JavaVM`/`JVMTIEnv`.

Warianty z wnętrza Javy: `com.sun.tools.attach.VirtualMachine.attach(pid)` →
`loadAgentPath(absolutePath)` (to samo, co `JVMTI.agent_load`) albo
`loadAgent(jar)` (agent javowy z `Agent-Class` i `agentmain`, czyli `Instrumentation`).
Attach można wyłączyć (`-XX:+DisableAttachMechanism`), wtedy zostaje tylko 2.1.

### 2.3 `System.load` z poziomu moda

Mod (Fabric/Forge) może w kodzie zawołać `System.load("C:\\...\\lib.dll")`.
To najprostsza droga dla „własnego natives", ale wymaga już uruchomionego kodu Javy
w grze — nie jest to wstrzyknięcie z zewnątrz.

### 2.4 Agent javowy + `Instrumentation`

`-javaagent:agent.jar` lub `loadAgent` przez attach. Daje `retransformClasses`,
`ClassFileTransformer` i podmianę bajtkodu **w locie** — to jest dokładnie mechanizm,
na którym stoją takie narzędzia jak HotSwap/Java agents. Wymaga JAR-a z manifestem
`Agent-Class`/`Premain-Class`, nie DLL-a.

### 2.5 Klasyczny Windows injection (i dlaczego jest złym pomysłem dla JVM)

```
OpenProcess -> VirtualAllocEx -> WriteProcessMemory(path) -> CreateRemoteThread(LoadLibraryA)
```

Działa na każdym procesie, w tym na `javaw.exe`. Ale:

- **Antivirus/EDR**: to najbardziej rozpoznawalna sygnatura injection (T1055.001,
  CAR-2013-10-002). Launchery i anticheaty (np. rozwiązania serwerowe) traktują ją
  jak cheat.
- **Brak kontekstu JVM**: `LoadLibrary` w obcym wątku nie daje `JNIEnv`; trzeba czekać
  na `JNI_OnLoad`, uważać na classloadery i safepointy. Zapis do sterty JVM bez
  safepointa = crash.
- **Kruche**: kolejność inicjalizacji, TLS, `DllMain` pod loader lockiem.
- Warianty poboczne (`SetWindowsHookEx`, `AppInit_DLLs`, `AppCertDLLs`) są jeszcze
  mniej przewidywalne i równie „głośne" dla AV.

### 2.6 Jak robią to cheaty

Typowo: własny launcher z podmienionym JAR-em/argumentami JVM, `-javaagent` albo
wstrzyknięcie do procesu + hooki na `glfw`/`opengl32`. To omija JVM-owe mechanizmy,
więc jest wykrywalne i lamie EULA/regulaminy serwerów. `mcjolt` świadomie tego nie
implementuje: cała „iniekcja" idzie przez mechanizm, który JVM sam wystawia.

## 3. Minecraft konkretnie

- Launcher przekazuje argumenty JVM (np. `-Xmx2G`, `-Djava.library.path=...`) i
  `-cp` z listą JAR-ów; od 1.20.5 wymagana jest **Java 21**.
- Fabric startuje przez `net.fabricmc.loader.impl.launch.knot.KnotClient`, który
  podmienia classloader i podaje modom mapowania (`FabricLoader.getMappingResolver()`,
  `mapClassName("intermediary", "net.minecraft.class_310")`).
- **Mixin** to nie plugin natywny: to transformer bajtkodu (`@Mixin`, `@Inject`,
  `@Redirect`) aplikowany przy ładowaniu klasy. Mixin config (`*.mixins.json`) wskazuje
  pakiet i listę klas mixinów.
- Natives (LWJGL, GLFW, OpenAL) są w JAR-ach modów/launchera i rozpakowywane przez
  `SharedLibraryLoader`; podmiana natives to podmiana pliku `.dll`, nie „injection".
- Anticheat i EULA: modyfikowanie procesu gry z zewnątrz jest tym, czego regulaminy
  serwerów zabraniają — kolejny argument, żeby trzymać się JVMTI.

## 4. „Konwersja modów" = remapping

### 4.1 Przestrzenie nazw

| warstwa | przykład | kto tego używa |
|---|---|---|
| obfuscated (oficjalna) | `bqv`, `djk$a` | klient Minecrafta, Mojang |
| intermediary | `net/minecraft/class_310` | Fabric (stabilne między wersjami) |
| Yarn (named) | `net/minecraft/client/MinecraftClient` | deweloperzy Fabric |
| Mojmap (official) | `net/minecraft/client/Minecraft` | Forge/NeoForge, Mojang mappings |

### 4.2 Tiny v2

```
tiny	2	0	intermediary	named
c	net/minecraft/class_310	net/minecraft/client/MinecraftClient
	m	()V	run	run
		f	Lnet/minecraft/class_310;	client	client
```

Kolumny po nagłówku to przestrzenie nazw; `c` = klasa, `m` = metoda, `f` = pole.
Pierwsza przestrzeń to źródło. Remapping to podmiana kolumny.

### 4.3 Gdzie w `.class` siedzą nazwy

Wszystko w **constant pool**:

- `CONSTANT_Utf8` — surowe napisy: nazwy klas (`net/minecraft/class_310`),
  deskryptory (`(Lnet/minecraft/class_1657;)V`), sygnatury generyczne
  (`Ljava/util/List<Lnet/minecraft/class_1657;>;`), nazwy pól/metod, literały.
- `CONSTANT_Class` → indeks UTF8 z nazwą klasy.
- `CONSTANT_NameAndType` → dwa indeksy UTF8 (nazwa + deskryptor).
- `CONSTANT_String` → indeks UTF8 z **literałem**. Tego nie wolno ruszać.
- Atrybuty `Signature`, adnotacje, `LocalVariableTable` też trzymają indeksy UTF8.

Dlatego remapping czyta constant pool, **podmienia treść wpisów UTF8** (indeksy
zostają te same, więc bajtkod, który operuje tylko na indeksach, nie wymaga zmian)
i kopiuje resztę pliku bajt w bajt. Kluczowy przypadek brzegowy: `javac` często
współdzieli jeden wpis UTF8 między `CONSTANT_Class` a `CONSTANT_String` o tej samej
treści. Wtedy trzeba **doklować wpis** (dopisać nowy UTF8 na końcu puli i przestawić
`CONSTANT_String`), inaczej albo zepsuje się literał, albo nie zmieni nazwa klasy.

### 4.4 Co się da, a co nie

| konwersja | możliwa? | narzędzia |
|---|---|---|
| official ↔ intermediary ↔ Yarn ↔ Mojmap | TAK | tiny-remapper, Loom `migrateMappings`, Ravel, Enigma |
| Fabric → Quilt | TAK (prawie 1:1) | loader Quilt czyta `fabric.mod.json` |
| zmiana wersji MC w obrębie tej samej przestrzeni | TAK, ale wymaga mapowań i testów | Loom, `migrateMappings` |
| Forge ↔ Fabric | NIE | inne API, inne lifecycle, inne eventy — to port, nie konwersja |
| mod obfuskowany → czytelny | TAK, jeśli są mapowania | tiny-remapper |

Poza `.class` trzeba jeszcze poprawić metadane: `fabric.mod.json` (`mixins`,
`accessWidener`, `entrypoints`), `*.mixins.json` (`package` + lista klas),
`*.accesswidener` (nazwy klas), nazwy wpisów w ZIP-ie i ścieżki w `META-INF/services`.

## 5. Jak `mcjolt` mapuje się na tę teorię

| komenda | co robi | teoria |
|---|---|---|
| `mcjolt inspect <jar>` | klasy, natives, `fabric.mod.json`, mixin configi, access widenery | rozpoznanie struktury moda |
| `mcjolt remap in.jar --mappings map.tiny --to named -o out.jar` | podmiana nazw w constant pool + nazwy wpisów ZIP | sekcja 4 |
| `mcjolt inject --pid <pid> --lib <dll>` | `jcmd <pid> JVMTI.agent_load <abs path>` | sekcja 2.2 |
| `mcjolt agent-path` | ścieżka zbudowanego agenta `mcjolt_agent.dll` | — |
| agent (`cdylib`) | `Agent_OnAttach` / `Agent_OnLoad`, `System.setProperty`, log | sekcja 1 i 2.1/2.2 |

Świadome ograniczenia: brak `CreateRemoteThread` (sekcja 2.5), brak konwersji
Fabric↔Forge (sekcja 4.4), brak przepisywania `*.mixins.json` (wymaga mapowań
metod, nie tylko klas).

## 6. Źródła

- JVMTI spec (Oracle): `Agent_OnLoad`, `Agent_OnAttach`, `JVMTI.agent_load`
- `jcmd` — dokumentacja JDK: `JVMTI.agent_load <path> [options]`
- Java Attach API: `com.sun.tools.attach.VirtualMachine#loadAgentPath`
- Wikipedia: DLL injection; MITRE ATT&CK T1055.001; CAR-2013-10-002
- Fabric: `fabric.mod.json`, mappings (intermediary/Yarn), `MappingResolver`
- Tiny v2 format (FabricMC mapping-io), tiny-remapper, Loom `migrateMappings`
- LWJGL `SharedLibraryLoader`, OpenJDK `include/jni.h` (kolejność funkcji JNI)
