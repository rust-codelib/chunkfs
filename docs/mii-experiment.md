# MII Chunker — Эксперимент по инкрементальной синхронизации

**Источники и статус:**
- **Первоисточник (`confirmed`):** C. Zhang, D. Qi, Z. Cai, W. Huang, X. Wang, W. Li, J. Guo, *"MII: A novel content defined chunking algorithm for finding incremental data in data synchronization"*, IEEE Access, vol. 7, pp. 86932–86945, 2019, DOI: `10.1109/access.2019.2926195`.
- **Обзор (`confirmed`):** M. Gregoriadis, L. Balduf, B. Scheuermann, Johan Pouwelse, *"A Thorough Investigation of Content-Defined Chunking Algorithms for Data Deduplication"*, `arXiv:2409.06066v3`, 2024 (Sec. IV-D, VI-B-2, Table XI, Appendix A Alg. 4).

---

## Что измеряли

Реализован алгоритм MII (`src/chunkers/mii.rs`) с выделенным конечным автоматом интервала (`pub mod state_machine`: `IntervalStateMachine`, `IntervalState`, `IntervalEvent`), конфигурацией на базе `ChunkerConfig` (`MiiConfig` / `MiiConfigError`, валидирующей `0 < min <= avg <= max` и `h ∈ 1..=256`), регистрацией `"mii"` в `ChunkerRegistry` (`src/chunkers/mod.rs`) и выводом порога `h` из `ChunkerConfig` по уравнению (2) из `arXiv:2409.06066v3` (Sec. IV-D):

$$\mu(h) = \left(\frac{\binom{256}{h}}{256^h}\right)^{-1} + h, \qquad P(h) = \frac{\binom{256}{h}}{256^h}$$

**Соответствие первоисточнику и обзору:**
- Порог `h` (обозначаемый `w` в `arXiv:2409.06066v3` Sec. IV-D и Table XI) задаёт длину строго возрастающей последовательности **байт** (`B[i-h+1] < ... < B[i]`, то есть `h - 1` строгих сравнений `B[k] > B[k-1]`), причём последний байт `B[i]` включается в завершаемый чанк. *(В Appendix A Alg. 4 обзора счётчик инициализируется `c <- 0` и сравнивается с `w`, что соответствует `w` переходам = `w + 1` байтам; наша реализация следует Sec. IV-D Eq. (2) и Table XI, где `w = 6` даёт Eq. (2) `770 B` / RAND `887 B`, а `w = 7` — Eq. (2) `5482 B` / RAND `6238 B`.)*
- Как отмечено в `arXiv:2409.06066v3` Sec. IV-D & Table XI, Eq. (2) недооценивает эмпирическое среднее на равномерно случайных данных (`RAND`) примерно на **13–15%** (`887 B` против `770 B` при `h = 6`; `6238 B` против `5482 B` при `h = 7`) из-за зависимости вероятностей несрабатывания перекрывающихся окон (`P(h) - P(h+1) ≈ (h/(h+1)) P(h)`). На нашем 2 MiB наборе `MII-pure-h7` (`min = 1, max = 32 KiB`, что для любого `h >= 2` математически эквивалентно неограниченному минимуму `min = 0`) дал `5943.7 B` (`SD = 5691.5 B`), что согласуется с Table XI с учётом обрезки на `max = 32 KiB`.
- На вырожденных входах: на потоке одинаковых байт (`0x00...`) условие `B[i] > B[i-1]` не срабатывает никогда и разбиение идёт детерминированно по `max`; на строго возрастающем потоке разрезы происходят сразу на `max(min, h)`.

**Инфраструктура эксперимента (`examples/mii_experiment.rs`, отчёт `experiments/mii/results.csv`):**
Эксперимент использует объединённую в `main` инфраструктуру `chunkfs::bench::generator` (Issue #11, PR #32 + PR #43) и `chunkfs::bench::incremental` (Issue #12, PR #43):
- Базовый файл `v0` генерируется через `SeededGenerator` (`DatasetKind::Random`), а цепочки версий `v0..vN` с истинными сдвигающими вставками/удалениями/заменами строятся через `IncrementalScenario::generate` и измеряются через `chunkfs::bench::incremental::measure`:
  1. **`single-256KiB` (`v0..v20`):** `base_size = 256 KiB`, `base_seed = 0x2026_0019`, `IncrementalScenario { steps: 20, seed: 0x2026_1019, edit_count: 1, edit_percentage: 1 }` (~2.5 KiB на правку).
  2. **`multi-2MiB` (`v0..v10`):** `base_size = 2 MiB`, `base_seed = 0x2026_0020`, `IncrementalScenario { steps: 10, seed: 0x2026_1020, edit_count: 8, edit_percentage: 1 }` (8 непересекающихся правок ~2.5 KiB каждая на версию).

**Сравниваемые алгоритмы** (единый `ChunkerConfig::new(2 KiB, 8 KiB, 32 KiB)`, за исключением `MII-pure-h7` и калибровки `SeqCDC-cal`; список `chunker_specs()` легко расширяется на `Gear` и `PCI` после их слияния):
- `MII-pure-h7` (`h = 7, min = 1, max = 32 KiB`) — чистый MII без `min`-skipping (`min = 1` математически идентичен `min = 0` для `h = 7 >= 2`, так как каждый сработавший интервал имеет длину `>= 7 > 1`).
- `MII-bounded-h7` (`h = 7, min = 2 KiB, avg = 8 KiB, max = 32 KiB`).
- `RabinCDC` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`; примечание: `cdc-chunkers::rabin` использует фиксированную внутреннюю маску и игнорирует `sizes.avg`, давая `Avg ≈ 15.4–15.7 KiB`, поэтому наряду с `AffBytes` сравниваются нормированные `AffCnt` и `Aff/Avg`).
- `FastCDC` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`).
- `QuickCDC` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`; замеры скорости проводятся на холодном проходе без межповторного кэширования дубликатов).
- `SeqCDC-cal` (`Increasing`, `min = 5 KiB, avg = 8 KiB, max = 32 KiB`; `min` откалиброван до `5 KiB`, чтобы эмпирический `Avg ≈ 7.8 KiB` совпадал с `MII-bounded-h7`).

**Метрики:**
1. **`BndAbs`** — каноническая `boundary_match_absolute` из `chunkfs::bench::incremental::Transition` (`src/bench/incremental.rs:69-70`): доля **всех** старых внутренних границ, совпавших на неизменных байтовых смещениях в `v(i+1)` (показывает масштаб сдвига потока).
2. **`BndAdj`** — каноническая `boundary_match_adjusted` из `Transition` (`src/bench/incremental.rs:73-74, 79-101`): доля старых внутренних границ вне строго внутренних точек удалённых/заменённых интервалов (с сохранением обоих концов `edit.offset` и `edit.offset + edit.removed`), найденных в `v(i+1)` с учётом сдвига `net_delta`.
3. **`BndJac`** — дополнительный симметричный индекс Жаккара для границ строго вне `[edit.offset, edit.offset + edit.removed]` (исключает оба конца правки и штрафует как потерю старых границ, так и появление лишних новых границ за пределами правки).
4. **`AffBytes` / `ChgAmp`** — канонические `affected_bytes` (суммарный размер чанков `v(i+1)` с новым содержимым) и `change_amplification = affected_bytes / edited_bytes` из `incremental::measure`, плюс точное число затронутых чанков **`AffCnt`** и нормировка **`Aff/Avg = affected_bytes / avg_chunk_size`** (колонка `affected_bytes_over_avg` в CSV).
5. **`MiB/s` (холодный одиночный проход) и `Avg / SD`** — скорость нарезки и статистика размеров чанков, плюс `criterion` (`benches/mii.rs`).

---

## Что получилось

### Режим 1: `single-256KiB` (`v0..v20`, `IncrementalScenario { steps: 20, edit_count: 1, edit_percentage: 1 }`)

| Algorithm | Family | Avg (B) | SD (B) | MiB/s | BndAbs | BndAdj | BndJac | AffCnt | AffBytes | ChgAmp | Aff/Avg |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `MII-pure-h7` | MII | 6518.4 | 5978.7 | 358.4 | 0.77934 | **1.00000** | **1.00000** | **1.05** | **14141.9** | **5.59** | 2.166 |
| `MII-bounded-h7` | MII | 9094.1 | 5629.5 | 459.2 | 0.76308 | **1.00000** | **1.00000** | **1.05** | 14410.2 | 5.70 | 1.583 |
| `RabinCDC` | BSW | 15684.7 | 11079.2 | 698.3 | 0.75521 | 0.98333 | 0.97022 | 1.35 | 29117.1 | 11.50 | 1.853 |
| `FastCDC` | BSW | 9809.2 | 5703.9 | **2630.8** | 0.74952 | 0.99414 | 0.98847 | 1.30 | 15945.8 | 6.29 | 1.629 |
| `QuickCDC` | BSW | 10320.9 | 3847.4 | 336.9 | 0.76924 | 0.98931 | 0.97981 | 1.40 | 15655.5 | 6.17 | **1.515** |
| `SeqCDC-cal` | Extrema | 7826.1 | 3234.7 | 1890.4 | 0.65871 | 0.86593 | 0.79339 | 5.30 | 43920.8 | 17.43 | 5.715 |

### Режим 2: `multi-2MiB` (`v0..v10`, `IncrementalScenario { steps: 10, edit_count: 8, edit_percentage: 1 }`)

| Algorithm | Family | Avg (B) | SD (B) | MiB/s | BndAbs | BndAdj | BndJac | AffCnt | AffBytes | ChgAmp | Aff/Avg |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `MII-pure-h7` | MII | 5943.7 | 5691.5 | 342.0 | 0.30293 | **0.99943** | **0.99887** | **10.40** | **112632.6** | **5.35** | 18.952 |
| `MII-bounded-h7` | MII | 7950.6 | 5563.0 | 452.3 | 0.30021 | 0.99847 | 0.99583 | 10.50 | 121866.9 | 5.79 | 15.329 |
| `RabinCDC` | BSW | 15441.1 | 10725.9 | 684.8 | 0.29044 | 0.98292 | 0.96658 | 11.30 | 246863.8 | 11.73 | 15.996 |
| `FastCDC` | BSW | 10008.2 | 4390.6 | **2583.7** | 0.29647 | 0.98702 | 0.97599 | 12.30 | 142872.2 | 6.79 | **14.285** |
| `QuickCDC` | BSW | 9637.8 | 4143.0 | 336.1 | 0.30064 | 0.98380 | 0.96664 | 13.30 | 138359.8 | 6.57 | 14.362 |
| `SeqCDC-cal` | Extrema | 7809.1 | 2973.2 | 1837.5 | 0.27315 | 0.85097 | 0.74791 | 49.50 | 386257.2 | 18.35 | 49.444 |

### Criterion benchmark (`benches/mii.rs`, буфер `2 MiB`, `sample-size 30`, холодный проход `PerIteration`)

| Benchmark | `chunk_data` (MiB/s) | `FileSystem::write_to_file` + SHA-256 (MiB/s) |
|---|---:|---:|
| `MiiH6` (`min=1, h=6`) | 321.40 | 234.52 |
| `MiiH7` (`min=1, h=7`) | 316.21 | 247.69 |
| `MiiDefault` (`min=2KiB, avg=8KiB, max=32KiB, h=7`) | 413.52 | 308.67 |
| `Rabin` | 711.61 | 438.15 |
| `Fast` | 2347.52 (`2.2925 GiB/s`) | 805.84 |
| `Quick` | 337.74 | 261.16 |
| `Seq` | 1015.00 | 541.44 |

*(Прямой вызов `MiiChunker::default()` без `Mutex`: `421.83 MiB/s`.)*

---

## Выводы

1. **Локализация изменений (ответ на вопрос эксперимента):** На обоих сценариях `IncrementalScenario` (при реальных сдвигах байт — `BndAbs ≈ 0.30` в `multi-2MiB` и `≈ 0.75–0.78` в `single-256KiB`) **MII обеспечивает лучшую локализацию изменений, чем все протестированные BSW- и экстремальные базлайны**:
   - В `single-256KiB` оба варианта MII (`MII-pure-h7` и `MII-bounded-h7`) достигли **1.00000** по `BndAdj` и `BndJac`, затронув в среднем всего `1.05` чанка (`ChgAmp = 5.59–5.70`), превзойдя `FastCDC` (`BndJac = 0.98847`, `AffCnt = 1.30`, `ChgAmp = 6.29`), `QuickCDC` (`0.97981`, `1.40`), `RabinCDC` (`0.97022`, `1.35`, `11.50`) и откалиброванный `SeqCDC-cal` (`0.79339`, `5.30`, `17.43`).
   - В `multi-2MiB` (8 правок за версию) `MII-pure-h7` и `MII-bounded-h7` сохранили `BndAdj = 0.99943 / 0.99847` (`BndJac = 0.99887 / 0.99583`) и наименьшие `AffCnt` (`10.40 / 10.50`) и `ChgAmp` (`5.35 / 5.79`), тогда как у `FastCDC` `BndJac = 0.97599` (`AffCnt = 12.30`), у `QuickCDC` `0.96664` (`13.30`), у `RabinCDC` `0.96658` (`11.30`), а у `SeqCDC-cal` `0.74791` (`49.50` затронутых чанков). Причина — предельно короткое локальное окно MII (`h = 7` байт) по сравнению с 48–64-байтным окном BSW и прыжковыми каскадами SeqCDC.
2. **Компромисс `min`-skipping (`offset + min.saturating_sub(h)`):** Ограничение `min = 2 KiB` (`MII-bounded-h7`) приближает `Avg(B)` к целевым `8 KiB` (`7950.6 B` в `multi-2MiB`), снижает `Aff/Avg` (`2.166 -> 1.583` и `18.952 -> 15.329`) и ускоряет нарезку на **~28–32%** (`342–358 -> 452–459 MiB/s` в эксперименте; `316 -> 414 MiB/s` в Criterion) при минимальном снижении `BndJac` (`0.99887 -> 0.99583` в `multi-2MiB` и `1.00000` в `single-256KiB`).
3. **Производительность (подтверждение `arXiv:2409.06066v3` Sec. VI-B-2):** Чистый MII работает на уровне `~316–358 MiB/s` (одного порядка с опубликованными `≈ 260 MiB/s` и `≈ 1 IPC` из-за плохой предсказуемости ветвлений `d[i] > d[i-1]`), существенно уступая `FastCDC` (`~2.29–2.57 GiB/s`, `2584–2631 MiB/s` в эксперименте) и `SeqCDC` (`~1.0–1.89 GiB/s`), но при `min = 2 KiB` (`414–459 MiB/s`) опережая холодный `QuickCDC` (`336–338 MiB/s`). В полном пайплайне `ChunkFS` с SHA-256 разрыв с `FastCDC` сокращается до ~2.6× (`308.7` против `805.8 MiB/s`).

---

## Воспроизведение

```bash
cargo fmt -- --check
cargo clippy --workspace --all-targets --all-features --offline -- -D warnings
cargo test --workspace --all-features --offline
cargo run --release --example mii_experiment --all-features --offline
cargo bench --bench mii --all-features --offline
```
