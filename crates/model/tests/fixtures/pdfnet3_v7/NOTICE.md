# Atribuição do áudio dos vetores de paridade do pDFNet3 Pro v7

Os arquivos desta pasta (`input.wav`, `enroll.wav`, `expected_out_*.wav` e os `.f32` derivados deles: embedding,
features do cadastro, tokens, lsnr, máscaras e ganhos) são **obras derivadas** de gravações de dois corpora sob
**Creative Commons Attribution 4.0 International (CC BY 4.0)**, https://creativecommons.org/licenses/by/4.0/.
Nenhum áudio do Common Voice nem de usuário do ClearCore está aqui.

| Caso | Alvo | Outra voz |
|---|---|---|
| `alvo_interf_sir0_snr10` | LibriSpeech dev-clean, falante 422 | VCTK 0.92, falante p280 |
| `alvo_snr0` | VCTK 0.92, falante p299 | (nenhuma) |
| `so_interf_snr20` | LibriSpeech dev-clean, falante 422 (só no cadastro) | VCTK 0.92, falante p280 |
| `voice_hold_neardet` | LibriSpeech dev-clean, falante 422 | VCTK 0.92, falante p280 |

## Fontes

- **CSTR VCTK Corpus: English Multi-speaker Corpus for CSTR Voice Cloning Toolkit (version 0.92)**.
  Junichi Yamagishi, Christophe Veaux, Kirsten MacDonald. University of Edinburgh, The Centre for Speech
  Technology Research (CSTR), 2019. https://doi.org/10.7488/ds/2645. Licença CC BY 4.0.
- **LibriSpeech ASR corpus** (subconjunto `dev-clean`). Vassil Panayotov, Guoguo Chen, Daniel Povey, Sanjeev
  Khudanpur, "Librispeech: an ASR corpus based on public domain audio books", ICASSP 2015.
  https://www.openslr.org/12/. Licença CC BY 4.0.

## Modificações

As gravações originais foram reamostradas para 48 kHz, cortadas, concatenadas, normalizadas em nível, misturadas
entre si e com ruído rosa sintético, e processadas pelo modelo pDFNet3 Pro v7 para gerar as saídas esperadas.
Gerado pelo repositório de treino (`scripts/export_v7.py` e `scripts/export_v7_voice_hold.py`, checkpoint
v7-A2 `ckpt-00006249`); os grafos ONNX reexportados são idênticos byte a byte aos do asset
`models/pdfnet3/pdfnet3-pro-v7-a2-300k-stateful-asset-v1.tar.gz`.

Os originais são fornecidos "como estão", sem garantia, pelos seus autores, que não endossam este projeto.
Estes derivados também são distribuídos sob CC BY 4.0.
