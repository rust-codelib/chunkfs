# MII Chunker — Эксперимент по инкрементальной синхронизации

**Источники и статус:**
- **Первоисточник (`confirmed`):** C. Zhang, D. Qi, Z. Cai, W. Huang, X. Wang, W. Li, J. Guo, *"MII: A novel content defined chunking algorithm for finding incremental data in data synchronization"*, IEEE Access, vol. 7, pp. 86932–86945, 2019, DOI: `10.1109/access.2019.2926195`.
- **Обзор (`confirmed`):** M. Gregoriadis, L. Balduf, B. Scheuermann, J. A. Pouwelse, *"A Thorough Investigation of Content-Defined Chunking Algorithms for Data Deduplication"*, `arXiv:2409.06066`, 2024.

---

## Что измеряли

Реализован алгоритм MII (`src/chunkers/mii.rs`) со state machine интервала (`state_machine::IntervalStateMachine`) и выводом порога `h` из `SizeParams` по формуле из `arXiv:2409.06066`:

$$\mu_{\text{raw}}(h) \approx \frac{256^h}{\binom{256}{h}} + (h - 1), \qquad P(h) = \frac{\binom{256}{h}}{256^h}$$

*(Примечание: на реальном потоке интервал длины `h` при сканировании с начала чанка срабатывает только в начале монотонного прогона, где вероятность старта равна $P(h) - P(h+1) \approx \frac{h}{h+1} P(h)$, поэтому эмпирическое среднее `MII-pure-h7` без ограничения `min` составляет `~6081–6245 B` против теоретической оценки $\mu_{\text{raw}}(7) = 5481\text{ B}$, т. е. $\approx 5481 \cdot \frac{8}{7} = 6264\text{ B}$.)*

Для оценки локализации изменений (`examples/mii_experiment.rs`, отчёт `experiments/mii/results.csv`) использованы два детерминированных режима версифицированных правок (`insert`/`delete`/`replace`):
1. **`single-256KiB` (`v0..v20`, 20 переходов, базовый размер `256 KiB`):** одиночные локальные правки от `64 B` до `4 KiB` в разных позициях файла (около 30–50 чанков на версию — высокая чувствительность стабильности границ к каскадам).
2. **`multi-2MiB` (`v0..v10`, 10 переходов, базовый размер `2 MiB`):** по 8 непересекающихся правок (`64..1024 B`) за одну версию, равномерно распределённых по файлу (повышенная статистическая мощность и вероятность попадания в окно чанкера).

Сравниваемые алгоритмы (`chunker_specs()` в `examples/mii_experiment.rs` легко расширяется для `Gear` и `PCI` после их слияния):
- `MII-pure-h7` (`h = 7, min = 0, max = 32 KiB`) — чистый MII без `min`-skipping
- `MII-bounded-h7` (`h = 7, min = 2 KiB, avg = 8 KiB, max = 32 KiB`)
- `RabinCDC` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`; примечание: `cdc-chunkers::rabin` использует фиксированную внутреннюю маску и игнорирует `sizes.avg`, давая `Avg ≈ 11.5–15.4 KiB`)
- `FastCDC` (`min = 2 KiB, avg = 8 KiB, max = 32 KiB`)
- `SeqCDC-cal` (`Increasing`, `min = 5 KiB, avg = 8 KiB, max = 32 KiB`; `min` откалиброван до `5 KiB`, чтобы эмпирический `Avg` совпадал с `~7.8 KiB` у `MII-bounded-h7`)

Метрики:
1. **`BndRec` / `BndJac` (Boundary Recall & Symmetric Jaccard):** доля и симметричный индекс Жаккара для внутренних границ строго вне всех изменённых интервалов `[edit_start, edit_end]` (учитывается сдвиг `net_delta` в `v(i+1)`; `BndJac` штрафует как потерю старых границ, так и появление лишних новых границ за пределами правки).
2. **`AffCnt` / `AffBytes`:** точное число и суммарный размер чанков в `v(i+1)`, чей SHA-256 отсутствует в `v(i)`.
3. **`ChgAmp` / `Aff/Avg`:** `affected_bytes / edited_bytes` и нормировка `affected_bytes / avg_chunk_size`.
4. **`MiB/s` и `Avg / SD`:** скорость нарезки и распределение размеров чанков, плюс микробенчмарки `criterion` (`benches/mii.rs`).

---

## Что получилось

### Режим 1: `single-256KiB` (`v0..v20`)

| Algorithm | Family | Avg (B) | SD (B) | MiB/s | BndRec | BndJac | AffCnt | AffBytes | ChgAmp | Aff/Avg |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `MII-pure-h7` | MII | 5143.4 | 5041.9 | 329.9 | **1.00000** | **1.00000** | 1.20 | **9892.5** | **51.42** | 1.921 |
| `MII-bounded-h7` | MII | 7189.2 | 4860.2 | 461.0 | **1.00000** | 0.99865 | 1.20 | 10280.5 | 52.19 | 1.429 |
| `RabinCDC` | BSW | 11468.7 | 7248.1 | 771.4 | 0.99545 | 0.99130 | 1.10 | 16202.5 | 61.25 | 1.413 |
| `FastCDC` | BSW | 9095.8 | 4325.2 | **3002.5** | 0.99821 | 0.99821 | **1.05** | 12517.4 | 55.40 | **1.376** |
| `SeqCDC-cal` | Extrema | 7751.3 | 3179.7 | 1758.4 | 0.92376 | 0.86892 | 3.70 | 28559.0 | 162.74 | 3.743 |

### Режим 2: `multi-2MiB` (`v0..v10`, 8 правок на версию)

| Algorithm | Family | Avg (B) | SD (B) | MiB/s | BndRec | BndJac | AffCnt | AffBytes | ChgAmp | Aff/Avg |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `MII-pure-h7` | MII | 6081.0 | 5676.4 | 327.5 | **0.99971** | **0.99971** | **8.40** | **68587.3** | **22.21** | 11.277 |
| `MII-bounded-h7` | MII | 8048.0 | 5492.1 | 435.5 | 0.99730 | 0.99463 | 8.90 | 72467.1 | 23.38 | **9.004** |
| `RabinCDC` | BSW | 15353.8 | 10435.3 | 717.4 | 0.98523 | 0.97026 | 10.20 | 217338.4 | 69.73 | 14.157 |
| `FastCDC` | BSW | 10161.4 | 4522.9 | **2372.7** | 0.99757 | 0.99469 | 8.70 | 109836.9 | 35.35 | 10.809 |
| `SeqCDC-cal` | Extrema | 7864.1 | 2633.5 | 1693.8 | 0.87350 | 0.77888 | 42.00 | 335512.3 | 109.28 | 42.632 |

### Criterion benchmark (`benches/mii.rs`, буфер `2 MiB`, `sample-size 30`, `--release`)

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

1. **Локализация изменений:** Чистый MII (`MII-pure-h7`) продемонстрировал наивысшую стабильность границ среди всех участников: `BndJac = 1.00000` в `single-256KiB` и `0.99971` в `multi-2MiB` (против `0.99130 / 0.97026` у `RabinCDC` и `0.86892 / 0.77888` у откалиброванного `SeqCDC-cal`, где в `multi-2MiB` затрагивается в среднем `42.0` чанка против `8.4–8.9` у MII). По сравнению с `FastCDC` (`0.99821 / 0.99469`) `MII-bounded-h7` (`0.99865 / 0.99463`) показывает практически идентичную локализацию (`8.9` против `8.7` затронутых чанков в `multi-2MiB`; `Aff/Avg = 9.00` против `10.81`).
2. **Роль `min`-skipping:** Ограничение `min = 2 KiB` (`MII-bounded-h7`) приближает `Avg(B)` к `8 KiB`, снижает нормированное число затронутых чанков (`Aff/Avg`: `1.921 -> 1.429` и `11.277 -> 9.004`) и повышает скорость на **~33–35%** (`330 -> 461 MiB/s`), лишь минимально снижая `BndJac` (`1.00000 -> 0.99865` и `0.99971 -> 0.99463`) из-за сдвига окна пропуска `min - h` при правках внутри чанка.
3. **Производительность (`arXiv:2409.06066` confirmed):** MII работает на уровне `~328–354 MiB/s` (`min=0`) и `~435–461 MiB/s` (`min=2 KiB`) — в ~5–6 раз медленнее `FastCDC` при чистой нарезке из-за побайтовых условных переходов (branch mispredicts), но в полном пайплайне `ChunkFS` с SHA-256 разница сокращается до ~2 раз (`285.9` против `587.0 MiB/s`).

---

## Воспроизведение

```bash
cargo test --all-features --offline
cargo clippy --all-targets --all-features --offline -- -D warnings
cargo run --release --example mii_experiment --all-features --offline
cargo bench --bench mii --all-features --offline
```
