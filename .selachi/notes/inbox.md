> desde chat · 2026-12-05 07:27

EX3 está en cola. Arranca solo en cuanto EX2-J y EX2-M cierren su proceso de opencode: ya entregaron su reporte, pero siguen abiertos terminando.

Lo lancé porque casi todos los reportes avisan de lo mismo: `crates/app` no compila hasta conectar sus eventos nuevos en la app. Sin ese paso no hay build que dejarte.

**Qué hace EX3:** conecta todo lo de chat, visor, git, terminal, notas, paneles y renombrar. Después deja `clippy` y los tests en verde en todo el proyecto, y escribe en su reporte una lista corta de cosas para que pruebes a mano.

**Después de EX3, solo:** se corre `clippy`, luego los tests y al final `cargo build -p app --release`. Los resultados quedan en `C:/tmp/briefs/final-*.log`.

Cuando termine te dejo un resumen para la mañana:
- dónde está el ejecutable;
- el estado de compilación y tests;
- qué probar primero.

**Ya limpié:**
- Moví las capturas que estaban sueltas en la raíz del repo a `C:/tmp/ex-shots`.
- Borré los `%TEMP%*.txt` basura.

No hice commits.

- [ ] | Col 1 | Col 2 | Col 3 |
| ----- | ----- | ----- |
|       |       |       |
|       |       |       |
Si EX3 tarda casi las dos horas que le doy, el proceso de fondo puede cortarse antes del build. En ese caso, el build lo lanzo yo después.
**``**- 