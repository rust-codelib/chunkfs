# MII Chunker — Эксперимент по инкрементальной синхронизации

**Источники и статус:**
- **Первоисточник (`confirmed`):** C. Zhang, D. Qi, Z. Cai, W. Huang, X. Wang, W. Li, J. Guo, *"MII: A novel content defined chunking algorithm for finding incremental data in data synchronization"*, IEEE Access, vol. 7, pp. 86932–86945, 2019, DOI: `10.1109/access.2019.2926195`.
- **Обзор (`confirmed`):** M. Gregoriadis, L. Balduf, B. Scheuermann, J. A. Pouwelse, *"A Thorough Investigation of Content-Defined Chunking Algorithms for Data Deduplication"*, `arXiv:2409.06066`, 2024.

---

## Что измеряли

Реализован алгоритм MII (`src/chunkers/mii.rs`) со state machine интервала (`state_machine::IntervalStateMachine`) и выводом порога `h` из `SizeParams` по формуле из `arXiv:2409.06066`:

$$\mu_{\text{raw}}(h) \approx \frac{256^h}{\binom{256}{h}} + (h - 1), \qquad P(h) = \frac{\binom{256}{h}}{256^h}$$

Для оценки локализации изменений при инкрементальной синхронизации (`examples/mii_experiment.rs`, отчёт `experiments/mii/results.csv`) сгенерирован детерминированный версифицированный датасет (`v0..v8`, базовый размер `4 MiB`, seed `0x2026_0019`):
- `v0 -> v1`: `insert` `256 B` (позиция 25%)
- `v1 -> v2`: `delete` `128 B` (позиция 50%)
- `v2 -> v3`: `replace` `512 B` (позиция 75%)
- `v3 -> v4`: `insert` `1024 B` (позиция 40%)
- `v4 -> v5`: `delete` `512 B` (позиция 60%)
- `v5 -> v6`: `replace` `64 B` (позиция 30%)
- `v6 -> v7`: `insert` `4096 B` (позиция 55%)
- `v7 -> v8`: `delete` `2048 B` (позиция 20%)

Сравнение проведено на выровненных `SizeParams` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`, кроме `MII-pure-h7` с `min = 0` для оценки влияния `min`-skipping):
- `MII-pure-h7` (`h = 7, min = 0, max = 32 KiB`)
- `MII-bounded-h7` (`h = 7, min = 2 KiB, avg = 8 KiB, max = 32 KiB`)
- `RabinCDC` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`)
- `FastCDC` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`)
- `SeqCDC` (`Increasing`, `min = 2 KiB, avg = 8 KiB, max = 32 KiB`)

*(Базлайны `Gear` и `PCI` пока отсутствуют в `main`; список `chunker_specs()` в `examples/mii_experiment.rs` легко расширяется после их слияния.)*

Метрики:
1. **Boundary stability** — доля внутренних границ `v(i)` строго вне редактируемого диапазона `[edit_start, edit_end)`, сохранившихся в `v(i+1)` с учётом сдвига `net_delta`.
2. **Affected bytes** — суммарный размер чанков в `v(i+1)`, чей SHA-256 отсутствует в `v(i)`.
3. **Change amplification** — `affected_bytes / edited_bytes` (где `edited_bytes = max(deleted_len, inserted_len)`).
4. **Affected chunks / edit** — `affected_bytes / avg_chunk_size` (нормировка на средний размер чанка, идеал для локальной правки ≈ 1–2 чанка).
5. **Throughput (MiB/s)** и распределение размеров чанков (**Avg / SD**), а также микробенчмарк `criterion` (`benches/mii.rs`).

---

## Что получилось

### Сводная таблица по переходам `v0..v8` (`examples/mii_experiment.rs`)

| Algorithm | Family | Avg (B) | SD (B) | MiB/s | Boundary Stability | Affected Bytes | Change Amp | Affected Chunks / Edit |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `MII-pure-h7` | MII | 6244.6 | 5936.5 | 333.8 | **1.00000** | **11180.2** | **48.98** | 1.791 |
| `MII-bounded-h7` | MII | 8107.4 | 5854.4 | 444.8 | **1.00000** | 11702.5 | 49.41 | 1.443 |
| `RabinCDC` | BSW | 15201.4 | 9947.5 | 710.4 | 0.99955 | 22377.5 | 100.44 | 1.472 |
| `FastCDC` | BSW | 9647.8 | 4668.8 | **2613.9** | **1.00000** | 13085.0 | 56.27 | **1.356** |
| `SeqCDC` | Extrema | 4910.0 | 2902.7 | 899.0 | 0.99707 | 19544.1 | 48.99 | 3.978 |

### Criterion benchmark (`benches/mii.rs`, буфер `2 MiB`, `sample-size 10`, `--release`)

| Benchmark | `chunk_data` (MiB/s) | `FileSystem::write_to_file` + SHA-256 (MiB/s) |
|---|---:|---:|
| `MiiH6` (`min=0, h=6`) | 370.50 | 259.12 |
| `MiiH7` (`min=0, h=7`) | 353.74 | 239.14 |
| `MiiDefault` (`min=2KiB, avg=8KiB, max=32KiB, h=7`) | 461.47 | 285.90 |
| `Rabin` | 721.68 | 367.88 |
| `Fast` | 2847.44 (`2.7807 GiB/s`) | 587.02 |
| `Seq` | 969.57 | 557.56 |

*(Прямой вызов `MiiChunker::default()` без `Mutex`: `459.82 MiB/s`.)*

---

## Выводы

1. **Локализация изменений:** MII (`MII-pure-h7` и `MII-bounded-h7`) показал идеальную стабильность границ **1.00000** на всех 8 версиях (включая вставки/удаления до 4 KiB): ни одна граница за пределами изменённого чанка не сместилась. На фоне `SeqCDC` (`BndStab = 0.99707`, всплеск до `15.58` затронутых чанков на `v6->v7`) и `RabinCDC` (`0.99955`, `22.4 KiB` затронутых байт) MII заметно лучше локализует правки. По сравнению с `FastCDC` (`1.00000`, `13.1 KiB`) MII даёт сопоставимую локализацию (`1.44` против `1.36` чанка на правку) и чуть меньший объём затронутых байт (`11.7 KiB`).
2. **Эффект `min`-skipping (`offset + min.saturating_sub(h)`):** Переход от `MII-pure-h7` (`min = 0`) к `MII-bounded-h7` (`min = 2 KiB`) приблизил средний размер чанка к целевым 8 KiB (`8107 B` против `6245 B`), снизил среднее число затронутых чанков (`1.791 -> 1.443`) и ускорил нарезку на **~33%** (`333.8 -> 444.8 MiB/s`) без потери стабильности границ (`1.00000`).
3. **Производительность (подтверждение `arXiv:2409.06066`):** Чистый MII работает на уровне `~334–354 MiB/s` из-за высокой доли условных переходов на каждом байте, существенно уступая `FastCDC` (`~2.6–2.8 GiB/s`). В полном конвейере записи `ChunkFS` с SHA-256 разрыв сглаживается (`285.9 MiB/s` против `587.0 MiB/s`), так как значительную долю времени занимает хеширование.

---

## Воспроизведение

```bash
cargo test --all-features --offline
cargo clippy --all-targets --all-features --offline -- -D warnings
cargo run --release --example mii_experiment --all-features --offline
cargo bench --bench mii --all-features --offline
```
