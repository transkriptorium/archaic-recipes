# source: archAIc printed-docs pipeline, runners/illus/prompts.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Illustration-description prompts. illus-desc-v1 = the exact text used in the pilot (describe.py) and approved for BNE production."""
PROMPT_VERSION = 'illus-desc-v1'
PROMPT = ('Esta es una ilustración de una página de «{titulo}», {fecha}.\n'
          '{pie}'
          'Texto de la página (primero el texto más cercano a la ilustración, luego el resto en orden de lectura): «{texto}»\n'
          'Describe la ilustración en 2–4 frases en español, relacionándola con el texto de la página: qué representa, a qué artículo '
          'o anuncio acompaña, y qué personas, lugares u objetos nombrados en el texto aparecen. Describe solo lo que se ve en la imagen y lo '
          'que afirman el pie o el texto de la página. No inventes datos: si un nombre, una fecha o un lugar no se puede saber por la imagen, '
          'el pie o el texto, escribe «no se puede determinar».')
PIE = 'Pie de la ilustración: «{c}».\n'
