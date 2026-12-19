# Temas

<p align="center"><img src="images/temas.png" alt="A ilha expandida nos temas Dracula, GitHub Light, Nord e Catppuccin Latte"></p>

O tema vale para a ilha, a paleta e as dicas. Escolha em **Configurações › Aparência**: cada cartão da galeria mostra a ilha nas cores do tema.

**Prontos:** Escuro (padrão), Claro, Dracula, Monokai, Sublime (Mariana), One Dark, Nord, Solarized Dark e Light, Gruvbox Dark, Tokyo Night, Catppuccin Mocha e Latte, GitHub Dark e Light, Rosé Pine, Night Owl, Ayu Mirage e Alto contraste.

<p align="center"><img src="images/config-temas.png" width="720" alt="Galeria de temas nas configurações"></p>

## Personalizar

Em **Aparência › Personalizar…** (ou `lintel.exe --settings=tema`) dá para mudar:

- **15 cores:** fundo, fundo final, texto, texto secundário, ícones, destaque, superfície, trilhos, borda e as cores de sistema (verde, amarelo, laranja, vermelho, azul e roxo). Cada uma tem o seletor de cores do Windows e um campo hexadecimal com transparência (`#RRGGBBAA`).
- **Destaque do Windows:** o destaque pode seguir a cor de destaque do sistema.
- **Fundo:** sólido ou em gradiente (vertical ou horizontal).
- **Fonte:** qualquer fonte instalada.
- **Forma:** cantos da compacta e da expandida, e as "orelhas" côncavas que ligam a ilha à borda.
- **Borda:** espessura e cor.
- **Plugins:** se as cores que os plugins mandam se adaptam ao tema.

Os prontos não mudam: a primeira mudança num deles cria a sua cópia (ex.: "Dracula (personalizado)") e passa a usá-la.

## Importar e exportar

**Exportar…** grava o tema em uso num `.json`; **Importar…** e **Colar** aceitam o mesmo formato. Campos que faltam vêm do Escuro, e números fora dos limites são ajustados. Os seus temas ficam em `%APPDATA%\Lintel\themes\<nome>.json`, e o `config.toml` guarda `theme = "dracula"` ou `theme = "user:<nome>"`.

```json
{
  "format": "lintel-theme", "version": 1, "name": "Meu tema", "author": "",
  "colors": { "background": "#282A36", "background_end": "#1E1F29", "text": "#F8F8F2", "accent": "#BD93F9" },
  "gradient": "solid", "border_width": 0,
  "shape": { "compact_radius": 14, "expanded_radius": 28, "ears": true },
  "font": "", "system_accent": false, "adapt_plugin_colors": true
}
```

## Cores nos plugins

Os plugins podem usar as cores do tema pelo nome (veja [Criar plugins](criar-plugins.md#cores)). Com "Adaptar as cores dos plugins" ligado (padrão), branco, cinzas e as cores de sistema conhecidas também viram as do tema; cores de marca ficam como estão. No tema Escuro nada muda.
