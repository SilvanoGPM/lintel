# Usando o Lintel

## A ilha

O Lintel vive no topo da tela, colado na borda, por cima dos outros apps. Ele fica escondido e cresce a partir do topo quando o mouse encosta lá. Na forma **compacta** mostra o essencial (a música, o timer, os medidores, o estado do Claude) e, com um clique, abre a **expandida**, com uma seção por plugin.

- **Encoste o mouse no topo da tela** para a ilha aparecer. Clique para expandir.
- **Atalho da ilha** (padrão **Win+Backspace**): abre e fecha a ilha expandida.
- **Atalho da paleta** (padrão **Win+Shift+F12**): abre a paleta de comandos.
- **Atalho de fixar** (sem padrão): deixa a ilha sempre à vista ou a solta. Também na paleta: "Fixar ou soltar a ilha".
- **Só a tecla Win:** qualquer um dos atalhos pode ser a tecla Win sozinha (grave apertando e soltando a Win). Combinações como Win+E e Win+D continuam normais, e o menu Iniciar segue no botão da barra de tarefas ou em Ctrl+Esc.
- **Ícone na bandeja:** clique abre e fecha a ilha. O menu tem "Paleta de comandos", "Configurações…", "Iniciar com o Windows" e "Sair". O **botão direito** na ilha abre o mesmo menu.
- A ilha some sozinha com um app em tela cheia.
- **Avisos:** quando algo pede atenção (o Claude esperando você, um lembrete, o timer acabando), a ilha desce sozinha por alguns segundos.

## Teclado na ilha

Aberta pelo atalho, a ilha pega o teclado (como a paleta) e o devolve para a janela de antes ao fechar:

- **Tab / Shift+Tab:** próximo e anterior item clicável da expandida (botões, linhas, capa…).
- **Setas:** o item mais próximo naquela direção.
- **Enter / Espaço:** ativa o item com o anel de foco. Na compacta, expande.
- **Esc:** fecha.

## Paleta de comandos

<p align="center"><img src="images/paleta.png" width="560" alt="Paleta de comandos buscando 'pomo'"></p>

Uma caixa de busca no topo da tela, no estilo do Raycast e do PowerToys Run. A busca é aproximada, por iniciais e começo de palavras ("vsc" acha "Visual Studio Code"). Ela encontra:

- **Comandos dos plugins:** tocar e pausar, rodar um script, abrir um favorito no VS Code, Zed, Explorer ou Terminal, ir para uma sessão do Claude, abrir o Gerenciador de Tarefas…
- **O próprio Lintel:** abrir, cada página de configurações, cada plugin, instalar plugin, reiniciar plugins.
- **Windows:** apps instalados (com ícone), páginas das Configurações do Windows (Bluetooth, som, tela…) e ações do sistema (bloquear, suspender, reiniciar, desligar).
- **Calculadora:** digite uma conta (`2+2*10`); Enter copia o resultado.

↑↓ navegam, Enter executa, Esc fecha (aberta pela lupa da ilha expandida, o Esc volta para a ilha). Ações marcadas com "pedir confirmação" precisam de Enter duas vezes.

**Comandos que recebem texto** (ex.: "Inserir TODO rápido"): o Enter abre um campo com o nome do comando num chip à esquerda; digite e aperte Enter para enviar. Quando o comando tem destinos (bancos do Notion, por exemplo), aparece uma linha por destino, com o padrão primeiro: ↓ e Enter escolhem outro. Esc, ou Backspace com o campo vazio, volta para a busca.

**Ordem:** sem nada digitado, os mais usados vêm primeiro (uso recente e frequente), depois os fixados pelos plugins (scripts e favoritos marcados "na ilha expandida"). Buscando, o uso só empurra para cima o que já casa bem com o texto, para um acerto fraco não passar na frente de um bom. A lista se atualiza sozinha quando os plugins mudam os comandos deles, sem tirar a seleção do item em que você está.
