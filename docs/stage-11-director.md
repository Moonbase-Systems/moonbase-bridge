# Etap 11: automatyczny realizator

Plan całości: `plans-stage11/plan-stage11-fable.md` (poza repozytorium). Decyzja: [ADR-014](./decisions.md).

## Dokument (format 5)
Bridge czyta `project.studio`, `scene.settings.director.enabled` i `project.settings.director`. Szczegóły pól: `crates/bridge-project/src/studio.rs`. Brak pól to dokument bez studia: realizator nie ma czego wybierać.

## Kogo pokazuje scena
Suma `target.personIds` kamer studia, których `sourceId` rysuje widoczny element sceny, w kolejności `studio.people`. Wspólna fixtura: `crates/bridge-project/tests/fixtures/studio/studio-room.json`.

## Kontrakt 1.14
(część E)

## Reguły i progi
(część E, strojenie w części I)

## Pomiary
(część G: obciążenie przy trzech kamerach)
