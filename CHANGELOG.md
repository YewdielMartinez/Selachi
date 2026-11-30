# Changelog

## v0.1.0 — primera versión pública

Terminal nativa para Windows (Rust + GPUI) pensada para trabajar con agentes de IA.

### Terminal
- ConPTY con Job Objects, integración de shell (OSC 7/133/633), bloques de comandos y completado con Tab inteligente.
- Perfiles de shell, historial configurable, cursor, copiar al seleccionar, Ctrl+V configurable, fuentes, tamaño e interlineado.
- Proyectos: agregar o crear un proyecto, proyecto seleccionado como destino de terminales y chats nuevos.

### Agentes
- Modo chat con Claude Code, Codex, OpenCode, Gemini y Antigravity: permisos por hilo, selector de modelo y esfuerzo leído de cada agente, copiar mensajes y conversaciones.
- Uso de tokens y coste por sesión y por semana.
- **Harness de delegación** (`selachi-agent` + servidor MCP): un agente delega en otro con límites de permiso, tiempo, presupuesto y profundidad; perfiles de subagente; modos de aprobación (preguntar, solo comandos permitidos, no preguntar) con lista de comandos bloqueados; registro de eventos por ejecución.
- **Equipos de agentes especializados**: roles (tester, backend, frontend, ciberseguridad, buenas prácticas… editables) en modo difusión, revisión o síntesis.
- **Mapa de subagentes**: árbol, grafo y línea de tiempo, actividad en vivo (mensajes, comandos, archivos, aprobaciones), agentes lanzados fuera de Selachi, agrupar, filtrar y buscar.

### Herramientas
- Git (ramas, worktrees, checkpoints, estado de PR y CI), monitor de procesos, visor de archivos con gramáticas como plugins, paleta de comandos, layouts y presets.
- Ajustes completos con atajos editables y tema Sistema / Claro / Oscuro / OLED con acento personalizable.

### Interfaz
- Componentes, tema e iconos extraídos a [motion-kit-gpui](https://github.com/YewdielMartinez/motion-kit-gpui) (línea de diseño de motion-kit).

### Rendimiento (Windows, release, en reposo)
- ~86 MB de RAM privada, ~224 ms de arranque, ~0,5 % de un núcleo.

### Notas
- Instalador por usuario (Inno Setup), sin firmar: SmartScreen avisa la primera vez.
- Licencia MIT.
