# Configurações

Abra pelo menu da bandeja ("Configurações…"), pela engrenagem da ilha expandida, pela paleta ou com `lintel.exe --settings`. Tudo vale na hora.

| Página | Opções |
|---|---|
| Geral | Iniciar com o Windows, esconder em tela cheia, abrir a pasta do arquivo, restaurar padrões |
| Aparecer | Aparecer ao encostar no topo, atraso para aparecer, área de ativação, atraso para esconder |
| Comportamento | Expandir ao parar o mouse em cima (+ atraso), clique na ilha compacta, sempre visível, visível enquanto toca mídia |
| Atalho | Atalhos da ilha, da paleta e de fixar (gravar a combinação; avisa se outro programa já a usa), alternar ou só abrir, abrir expandida ou compacta, fechar sozinha |
| Posição | Monitor, posição horizontal livre (a ilha pode ser **arrastada** com a página aberta), centralizar |
| Aparência | [Tema](temas.md) (galeria, personalizar, importar/exportar, copiar/colar), tamanho (escala tudo), largura máxima da compacta, largura da expandida, opacidade, blur do fundo, velocidade das animações |
| Plugins | Ligar/desligar, configurar, reiniciar, ver log, remover e instalar plugins |

<p align="center"><img src="images/config-plugins.png" width="720" alt="Página de plugins nas configurações"></p>

## Onde ficam os dados

Tudo fica em `%APPDATA%\Lintel` e passa intacto por atualizações:

| Caminho | O que é |
|---|---|
| `config.toml` | As configurações. Pode ser editado à mão; o app reescreve o arquivo ao salvar. |
| `themes\<nome>.json` | Os seus temas. |
| `plugins\<id>\` | Plugins instalados por você. |
| `plugin-data\<id>.json` | As configurações de cada plugin. |
| `logs\<id>.log` | O log de cada plugin (botão "Ver log" na página dele). |
| `cache\` | Ícones de sites, histórico da área de transferência (se salvo), resultado da verificação de disco… |
| `habits\` | Os hábitos e o histórico deles. |

O token do Notion fica no Gerenciador de Credenciais do Windows (`lintel:notion`), nunca em arquivo.
