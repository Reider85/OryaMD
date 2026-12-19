# OryaMD — ADR (Architecture Decision Records)

> Каталог архитектурных решений OryaMD. Каждая запись фиксирует контекст,
> решение, отвергнутые альтернативы и последствия. Полный спек —
> [ARCHITECT.md](../ARCHITECT.md); задачи — [BACKLOG.md](../BACKLOG.md).

| ADR | Решение | Стадия | Раздел ARCHITECT.md |
|---|---|---|---|
| [ADR-0001](ADR-0001-unified-ir-pipeline.md) | Единый IR и конвейер «декодер → IR → детектор → рендерер» | MVP | §2, §4, §9 |
| [ADR-0002](ADR-0002-streaming-backpressure.md) | Стриминг, bounded-каналы и backpressure | MVP | §5 |
| [ADR-0003](ADR-0003-decoder-families-engines.md) | Семейства декодеров на общих движках | ALPHA | §6.1 |
| [ADR-0004](ADR-0004-doc-profile.md) | DocProfile — контекст документа при O(константа) памяти | ALPHA | §4.1 |
| [ADR-0005](ADR-0005-heuristic-escalation.md) | Каскадная эскалация эвристик (tier 0 → 2) | ALPHA | §5.5 |
| [ADR-0006](ADR-0006-confidence-merge.md) | Confidence-merge нативной структуры и эвристик + `--explain` | ALPHA | §7.5 |
| [ADR-0007](ADR-0007-json-xml-tabular-mapping.md) | JSON/XML → табличные структуры (child-tables, чанки) | BETA | §8 |
| [ADR-0008](ADR-0008-ffi-bindings.md) | Один C-ABI — единая точка интеграции биндингов | PROD | §10 |
| [ADR-0009](ADR-0009-event-logging.md) | Событийная модель логирования и инвариант «по логам — причина» | BETA | §16 |
| [ADR-0010](ADR-0010-staged-release.md) | Стадийный релиз и дистрибуция | все | §12, §21 |
| [ADR-0011](ADR-0011-core-gui-split.md) | Одно ядро, много оболочек: GUI в запускаемых версиях, библиотеки без UI | ALPHA–FUTURE | §2, §3, §12, §21 |
