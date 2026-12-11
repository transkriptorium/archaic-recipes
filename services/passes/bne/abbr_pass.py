# source: archAIc printed-docs pipeline, runners/bne/abbr_pass.py, copied verbatim
# edited: the private training path replaced by the ABBR_LORA_DIR env var
"""Production abbreviation pass (approved 17 Nov; = pilots5.py, round 5: recall 96.1% on the unseen third draw at WC >= 0.5). venv: qwen_vllm.
Usage: abbr_pass.py <shard_dir> --parquet <shard.parquet> --theme <theme>     (or --images <dir> with <page_key>.* files)
For every line (not in a TextBlock TYPE="stamp") that holds a token of abbreviation shape, one guided Qwen3-VL call (vLLM service, SERVICE_URL) with the
line crop, the line text, the neighbour lines, the gender paragraph and few-shots asks for up to 3 candidate expansions per abbreviation; the
filters (shape, initials, hyphenation fragments (d)/(f), roman numerals (e), period-/accent-only), the formula table, the standard-abbreviation prior
and the gender check are exactly pilots5.py's. Every kept candidate with WC >= MIN_WC (0.5) is written, in rank order, as
<ALTERNATIVE PURPOSE="qwen-expansion WC=x.xx">expansion</ALTERNATIVE> under the abbreviation's String. CONTENT and every other node are never changed.
All model calls finish before the first ALTO file is written: on any error no file is touched (the caller ships without expansions).
Writes <shard_dir>/abbr_stats.json (ok, pages, abbr_lines_called, expansions, abbr_words, abbr_failures, s_per_page, ...) and
<shard_dir>/abbr_expansions.jsonl (one record per expanded word). Exit code 0 on success, 1 on failure (stats still written)."""
import sys, os, re, io, json, glob, math, time, unicodedata, argparse, traceback
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, HERE); sys.path.insert(0, os.path.join(os.path.join(HERE, '..', '..', 'models', 'bne'), 'services'))
sys.path.insert(0, os.path.join(HERE, '..', '..', 'models', 'bne')); from img_safe import open_rgb   # 21 Nov: tolerant image decode (IMAGE_TRUNCATED_OK)
import numpy as np
from PIL import Image, ImageDraw, ImageFont
from types import SimpleNamespace
from lxml import etree as ET
from vllm import SamplingParams
from vllm.sampling_params import StructuredOutputsParams
from vllm_client import ServiceLLM
Image.MAX_IMAGE_PIXELS = None
MIN_WC = float(os.environ.get('ABBR_MIN_WC', '0.5')); CHUNK = int(os.environ.get('ABBR_CHUNK_PAGES', '25')); INFLIGHT = int(os.environ.get('ABBR_INFLIGHT', '3')); PROMPT_LAYOUT = os.environ.get('ABBR_PROMPT_LAYOUT', 'r5')
PROMPT_VERSION = 'abbr-alts-r5' + ('' if PROMPT_LAYOUT == 'r5' else '-' + PROMPT_LAYOUT)
MODEL = 'Qwen/Qwen3-VL-8B-Instruct'; PAD = 1; TALL = 2.0; TALL_WIDEN = 1.0
llm = ServiceLLM(os.environ.get('SERVICE_URL', 'http://127.0.0.1:8300'), MODEL); TOK = llm.get_tokenizer()
qn = lambda e: e.tag.split('}')[-1]
fold = lambda s: ''.join(c for c in unicodedata.normalize('NFKD', s or '') if not unicodedata.combining(c)).lower()
_W = r'[ \n]{0,6}'; _S = r'"([^"\\\n]|\\["\\/bfnrt])*"'; _C = r'(0(\.[0-9]{1,3})?|1(\.0{1,3})?)'
_E = (r'\{' + _W + r'"word_idx"' + _W + ':' + _W + r'[0-9]{1,3}' + _W + ',' + _W + r'"abbr"' + _W + ':' + _W + _S + _W + ',' + _W + r'"expansion"' + _W + ':' + _W + _S
      + _W + ',' + _W + r'"conf"' + _W + ':' + _W + _C + _W + r'\}')
LINE_RE = r'\{' + _W + r'"text"' + _W + ':' + _W + _S + _W + ',' + _W + r'"expansions"' + _W + ':' + _W + r'\[' + _W + r'(' + _E + r'(' + _W + ',' + _W + _E + r'){0,19})?' + _W + r'\]' + _W + r'\}'
HYP10_RE = r'\{' + _W + r'"hypotheses"' + _W + ':' + _W + r'\[' + _W + _S + r'(' + _W + ',' + _W + _S + r'){9}' + _W + r'\]' + _W + r'\}'
GENDER = ("When you expand an abbreviation, first determine the grammatical gender of the word or name that follows it (or that it refers to), and make "
          "the expansion agree with it. For example: D. + female name → Doña, D. + male name → Don; Sr./Sra., Excmo./Excma., Ilmo./Ilma., dho./dha. "
          "(dicho/dicha) follow the noun's gender. If the gender cannot be determined from the line and its neighbours, give the expansion a lower confidence.")
FEWSHOT = ('Examples (input line -> output):\n'
           '"D. Valentina Pérez, viuda de" -> {"text":"D. Valentina Pérez, viuda de","expansions":[{"word_idx":1,"abbr":"D.","expansion":"Doña","conf":0.95}]}\n'
           '"por D. Juan Valera" -> {"text":"por D. Juan Valera","expansions":[{"word_idx":2,"abbr":"D.","expansion":"Don","conf":0.97}]}\n'
           '"Dª Rosa y la Sra. Marquesa" -> {"text":"Dª Rosa y la Sra. Marquesa","expansions":[{"word_idx":1,"abbr":"Dª","expansion":"Doña","conf":0.95},{"word_idx":5,"abbr":"Sra.","expansion":"Señora","conf":0.95}]}\n'
           '"la D.ª María, hija de" -> {"text":"la D.ª María, hija de","expansions":[{"word_idx":2,"abbr":"D.ª","expansion":"Doña","conf":0.95}]}\n'
           '"por J. Rius y M. Garnier" -> {"text":"por J. Rius y M. Garnier","expansions":[]}   (personal initials are NOT expanded)\n'
           '"dijo q. á la dha. casa" -> {"text":"dijo q. á la dha. casa","expansions":[{"word_idx":2,"abbr":"q.","expansion":"que","conf":0.9},{"word_idx":5,"abbr":"dha.","expansion":"dicha","conf":0.9}]}   (the text keeps "á" exactly as printed)\n')
INSTR_SINGLE = ("Transcribe the one printed text line in the image exactly as written: diplomatic transcription, keep the original spelling, accents and "
                "abbreviations, do not expand anything in the text and do not modernise. Then list the abbreviated words of that line with their full "
                "expansion. Do not expand personal initials (a single capital letter + '.' before a surname). Do not list words that are not abbreviations "
                "(an accent change is not an expansion). " + GENDER + "\n" + FEWSHOT +
                'Answer only with JSON of the form {"text":"...","expansions":[{"word_idx":1,"abbr":"...","expansion":"...","conf":0.9}]}; word_idx counts the words of your "text" from 1.')
FEM = set(fold(x) for x in '''María Josefa Juana Francisca Antonia Dolores Carmen Isabel Manuela Teresa Ana Rosa Concepción Concha Mercedes Pilar Ramona Joaquina
Vicenta Luisa Catalina Margarita Petra Josefina Amalia Elena Elisa Emilia Eugenia Julia Clara Inés Lucía Magdalena Paula Rafaela Valentina Victoria
Agustina Asunción Encarnación Engracia Felisa Fermina Gertrudis Gregoria Isidora Leonor Matilde Micaela Natividad Nicolasa Paz Remedios Sofía Tomasa
Ventura Beatriz Casilda Celestina Clotilde Eulalia Faustina Filomena Gabriela Genoveva Juliana Lorenza Marcelina Mariana Patrocinio Purificación
Rita Rosalía Salvadora Soledad Susana Victoriana Virginia Adelaida Adela Aurora Blanca Carlota Cecilia Emilia Esperanza Eusebia Fernanda Gloria
Leocadia Luciana Mónica Pascuala Polonia Prudencia Raimunda Sabina Segunda Severa Sinforosa Valeriana Viuda'''.split())
MAS = set(fold(x) for x in '''Juan José Francisco Antonio Manuel Pedro Luis Joaquín Ramón Miguel Vicente Rafael Fernando Carlos Andrés Pablo Tomás Felipe Agustín
Ricardo Federico Eduardo Enrique Emilio Fermín Gabriel Gregorio Ignacio Jaime Jorge Julián Lorenzo Mariano Martín Mateo Nicolás Ramiro Román Salvador
Santiago Sebastián Severo Valentín Víctor Alfonso Alberto Alejandro Augusto Benito Bernardo Claudio Diego Domingo Esteban Eugenio Félix Gonzalo
Guillermo Gumersindo Isidro Juliano León Marcelino Mauricio Narciso Pascual Patricio Pío Prudencio Raimundo Segundo Silvestre Teodoro Valeriano
Joaquim Juli Josep Rafel Gaspar Baltasar Melchor Cayetano Celestino Cristóbal Dámaso Eusebio Faustino Florencio Ildefonso Macario Modesto
Laureano Oscar Óscar Teodolindo Rafał Adolfo Agapito Alejo Amadeo Anselmo Arturo Basilio Benigno Bruno Camilo Casimiro Ceferino Ciriaco Clemente
Conrado Cosme Crisanto Daniel Demetrio Desiderio Dionisio Edmundo Eladio Eloy Emiliano Ernesto Evaristo Ezequiel Fabián Facundo Fidel Francesc
Genaro Gerardo Germán Gil Hermenegildo Higinio Hilario Honorio Horacio Isaac Jacinto Jenaro Jerónimo Juli Justo Leandro Leopoldo Lucas Luciano
Máximo Marcos Marcial Matías Moisés Nemesio Nicanor Norberto Octavio Olegario Pelayo Plácido Policarpo Primitivo Rogelio Rufino Saturnino Serafín
Simón Sixto Teófilo Telesforo Timoteo Toribio Urbano Valentín Venancio Wenceslao Zacarías Albert Jean Pierre Henri Charles Louis Paul Georges
Emile Jules Albert Karl Wilhelm Friedrich Heinrich Otto Giuseppe Giovanni Carlo Luigi Pietro Paolo'''.split())
AMBIG = set(fold(x) for x in 'Trinidad Rosario Cruz Reyes Guadalupe Jesús Sacramento Consolación Belén Angeles Ángeles'.split())
FEMCUE = re.compile(r'\b(la dicha|viuda|hija de|esposa|señora|sra\.|doña|religiosa|monja)\b', re.I)
SHAPE = re.compile(r'^[A-Za-zÁÉÍÓÚÑÜáéíóúñü]{1,4}\.$|^[A-Za-zÁÉÍÓÚÑÜáéíóúñü]+[ªº]\.?$|^[A-Za-z]\.[ªº]$')
INITIAL = re.compile(r'^[A-ZÁÉÍÓÚÑ]\.$')


def crop(im, poly):
    W, H = im.size; a = np.asarray(poly, float); x0, y0, x1, y1 = a[:, 0].min(), a[:, 1].min(), a[:, 0].max(), a[:, 1].max()
    cx0, cy0 = max(0, int(math.floor(x0)) - PAD), max(0, int(math.floor(y0)) - PAD)
    c = im.crop((cx0, cy0, min(W, int(math.ceil(x1)) + PAD + 1), min(H, int(math.ceil(y1)) + PAD + 1)))
    if c.size[0] < 4 or c.size[1] < 4: return c.resize((max(4, c.size[0]), max(4, c.size[1])))
    m = Image.new('L', c.size, 0); ImageDraw.Draw(m).polygon([(px - cx0, py - cy0) for px, py in a.tolist()], fill=255)
    bgc = tuple(int(v) for v in np.percentile(np.asarray(c).reshape(-1, 3), 90, axis=0))
    return Image.composite(c, Image.new('RGB', c.size, bgc), m)




def pieces(c):
    if hasattr(c, 'pieces_'): return c.pieces_   # a line's slice of a block answer (block layout)
    ids = list(c.token_ids); prev = ''; out = []
    for n, (tid, lp) in enumerate(zip(ids, c.logprobs or [])):
        cur = TOK.decode(ids[:n + 1], skip_special_tokens=True); out.append((cur[len(prev):], float(lp[tid].logprob) if lp and tid in lp else 0.0)); prev = cur
    return out








raw_ = lambda s: re.sub(r'\s+', ' ', s or '').strip()





_CAND = r'\{' + _W + r'"expansion"' + _W + ':' + _W + _S + _W + ',' + _W + r'"conf"' + _W + ':' + _W + _C + _W + r'\}'
_E3 = (r'\{' + _W + r'"word_idx"' + _W + ':' + _W + r'[0-9]{1,3}' + _W + ',' + _W + r'"abbr"' + _W + ':' + _W + _S + _W + ',' + _W + r'"candidates"' + _W + ':' + _W
       + r'\[' + _W + _CAND + r'(' + _W + ',' + _W + _CAND + r'){0,2}' + _W + r'\]' + _W + r'\}')
ALT_RE = r'\{' + _W + r'"text"' + _W + ':' + _W + _S + _W + ',' + _W + r'"expansions"' + _W + ':' + _W + r'\[' + _W + r'(' + _E3 + r'(' + _W + ',' + _W + _E3 + r'){0,19})?' + _W + r'\]' + _W + r'\}'
FEWSHOT3 = ('Examples (input line -> output):\n'
            '"D. Valentina Pérez, viuda de" -> {"text":"D. Valentina Pérez, viuda de","expansions":[{"word_idx":1,"abbr":"D.","candidates":[{"expansion":"Doña","conf":0.95}]}]}\n'
            '"por D. Juan Valera" -> {"text":"por D. Juan Valera","expansions":[{"word_idx":2,"abbr":"D.","candidates":[{"expansion":"Don","conf":0.97}]}]}\n'
            '"D. Trinidad Gómez" -> {"text":"D. Trinidad Gómez","expansions":[{"word_idx":1,"abbr":"D.","candidates":[{"expansion":"Doña","conf":0.6},{"expansion":"Don","conf":0.5}]}]}   (gender unclear: both)\n'
            '"Dª Rosa y la Sra. Marquesa" -> {"text":"Dª Rosa y la Sra. Marquesa","expansions":[{"word_idx":1,"abbr":"Dª","candidates":[{"expansion":"Doña","conf":0.95}]},{"word_idx":5,"abbr":"Sra.","candidates":[{"expansion":"Señora","conf":0.95}]}]}\n'
            '"Loc. cit." -> {"text":"Loc. cit.","expansions":[{"word_idx":1,"abbr":"Loc.","candidates":[{"expansion":"loco","conf":0.8},{"expansion":"lugar","conf":0.4}]},{"word_idx":2,"abbr":"cit.","candidates":[{"expansion":"citato","conf":0.8},{"expansion":"citado","conf":0.6}]}]}\n'
            '"por J. Rius y M. Garnier" -> {"text":"por J. Rius y M. Garnier","expansions":[]}   (personal initials are NOT expanded)\n'
            '"dijo q. á la dha. casa" -> {"text":"dijo q. á la dha. casa","expansions":[{"word_idx":2,"abbr":"q.","candidates":[{"expansion":"que","conf":0.9}]},{"word_idx":5,"abbr":"dha.","candidates":[{"expansion":"dicha","conf":0.9}]}]}\n')
FORMULAS = [   # (abbreviation sequence, expansions) - longest first; a high-confidence candidate source alongside the model
    (['Q.', 'E.', 'P.', 'D.'], ['que', 'en', 'paz', 'descanse']), (['q.', 'b.', 's.', 'm.'], ['que', 'besa', 'su', 'mano']),
    (['q.', 'b.', 's.', 'p.'], ['que', 'besa', 'sus', 'pies']), (['Q.', 'B.', 'S.', 'M.'], ['que', 'besa', 'su', 'mano']),
    (['S.', 'S.', 'S.'], ['su', 'seguro', 'servidor']), (['Q.', 'D.', 'G.'], ['que', 'Dios', 'guarde']), (['q.', 'D.', 'g.'], ['que', 'Dios', 'guarde']),
    (['D.', 'E.', 'P.'], ['descanse', 'en', 'paz']), (['R.', 'I.', 'P.'], ['requiescat', 'in', 'pace']), (['S.', 'M.'], ['Su', 'Majestad']),
    (['V.', 'M.'], ['Vuestra', 'Majestad']), (['V.', 'E.'], ['Vuestra', 'Excelencia']), (['V.', 'S.'], ['Vuestra', 'Señoría']), (['S.', 'A.'], ['Su', 'Alteza']),
    (['N.', 'S.'], ['Nuestro', 'Señor']), (['P.', 'D.'], ['post', 'data']), (['Vds.'], ['Ustedes']), (['Uds.'], ['Ustedes']), (['Vd.'], ['Usted']),
    (['Ud.'], ['Usted']), (['Rdmo.'], ['Reverendísimo']), (['Rdma.'], ['Reverendísima']), (['s.', 'f.'], ['sustantivo', 'femenino']), (['s.', 'm.'], ['sustantivo', 'masculino']),
    (['Loc.', 'cit.'], ['loco', 'citato']), (['loc.', 'cit.'], ['loco', 'citato']), (['op.', 'cit.'], ['opere', 'citato']), (['ob.', 'cit.'], ['obra', 'citada'])]
STD = {   # standard abbreviations (RAE list and common 19th-c. usage): a prior candidate, never a replacement
    'gr.': 'griego', 'lat.': 'latín', 'fr.': 'francés', 'ingl.': 'inglés', 'al.': 'alemán', 'it.': 'italiano', 'pl.': 'plural', 'sing.': 'singular',
    'adj.': 'adjetivo', 'adv.': 'adverbio', 'cap.': 'capítulo', 'pág.': 'página', 'págs.': 'páginas', 'núm.': 'número', 'vol.': 'volumen', 't.': 'tomo',
    'ed.': 'edición', 'etc.': 'etcétera', 'id.': 'ídem', 'íd.': 'ídem', 'ib.': 'ibídem', 'ibíd.': 'ibídem', 'Dr.': 'Doctor', 'Dres.': 'Doctores', 'Sr.': 'Señor',
    'Sra.': 'Señora', 'Sres.': 'Señores', 'Srta.': 'Señorita', 'Excmo.': 'Excelentísimo', 'Excma.': 'Excelentísima', 'Ilmo.': 'Ilustrísimo',
    'Ilma.': 'Ilustrísima', 'ptas.': 'pesetas', 'pts.': 'pesetas', 'rs.': 'reales', 'Sto.': 'Santo', 'Sta.': 'Santa', 'Ntra.': 'Nuestra', 'Ntro.': 'Nuestro',
    'C.ª': 'Compañía', 'Cía.': 'Compañía', 'dho.': 'dicho', 'dha.': 'dicha', 'Admón.': 'Administración', 'Gral.': 'General', 'admón.': 'administración',
    'apdo.': 'apartado', 'avda.': 'avenida', 'c.': 'calle', 'Núm.': 'Número', 'cts.': 'céntimos', 'kg.': 'kilogramos', 'gr': 'gramos', 'ej.': 'ejemplo',
    'Sin.': 'Sinónimo', 'sin.': 'sinónimo', 'Rdo.': 'Reverendo', 'P.': 'Padre', 'Fr.': 'Fray', 'Lic.': 'Licenciado', 'Ldo.': 'Licenciado', 'q.': 'que'}
STD_CI = {k.lower(): v for k, v in STD.items() if len(k.rstrip('.')) > 1}   # round 5: case-insensitive, multi-letter keys only


def std_lookup(ab):
    if ab in STD: return STD[ab]
    v = STD_CI.get(ab.lower())
    return None if v is None else (v[:1].upper() + v[1:] if ab[:1].isupper() else v)


ROMAN = re.compile(r'^[IVXLC]+\.$')
LADY = re.compile(r'^(d\.|dª|d\.ª|da\.|d\.a|dn\.|dna\.)$')


def gender_adjust(ab, nxt, ctx, cands):
    """cands: [[expansion, wc]] -> adjusted list, tag. Clear gender: promote the agreeing form (add it if missing), demote the other (x0.3), drop it
    only on strong evidence (the first name itself is in the list). Ambiguous (AMBIG name, hyphenated or unknown next word): both Don and Doña kept
    with comparable WC (the missing one added at 0.8 x the other)."""
    if not LADY.match(fold(ab)): return cands, ''
    hyph = nxt.endswith(('-', '¬')); nf = fold(re.sub(r'[^\w]', '', nxt))
    up = lambda w: w if not cands or cands[0][0][:1].isupper() else w.lower()
    def get(w): return next((c for c in cands if fold(c[0]) == fold(w)), None)
    fem = (not hyph) and (nf in FEM or (FEMCUE.search(ctx) and nf not in MAS and nf not in AMBIG and nf))
    mas = (not hyph) and nf in MAS
    if fem or mas:
        good, bad = ('Doña', 'Don') if fem else ('Don', 'Doña'); g = get(good); b = get(bad); top = max([c[1] for c in cands] or [0.9])
        if g is None: cands.append([up(good), max(top, 0.9)])
        else: g[1] = max(g[1], top)
        if b is not None:
            if (fem and nf in FEM) or (mas and nf in MAS): cands.remove(b)
            else: b[1] *= 0.3
        return cands, 'fem' if fem else 'mas'
    a = get('Doña'); o = get('Don')
    if not hyph and o is not None and o[1] >= 0.99 and nf not in FEM and not FEMCUE.search(ctx):   # round 4: the model is sure and nothing says female
        if a is not None: a[1] *= 0.3
        return cands, 'model_don'
    if a is None and o is not None: cands.append([up('Doña'), 0.8 * o[1]])
    elif o is None and a is not None: cands.append([up('Don'), 0.8 * a[1]])
    elif a is None and o is None: cands += [[up('Don'), 0.5], [up('Doña'), 0.5]]
    return cands, 'ambiguous'



INSTR3 = ("List the abbreviated words in this line. For each, give up to 3 candidate expansions, most likely first, each with a confidence "
          "between 0 and 1. Do not change the text. Do not expand personal initials (a single capital letter + '.' before a surname). Do not list words "
          "that are not abbreviations (an accent change is not an expansion). " + GENDER + "\n" + FEWSHOT3 +
          'Answer only with JSON of the form {"text":"...","expansions":[{"word_idx":1,"abbr":"...","candidates":[{"expansion":"...","conf":0.9}]}]}.')

# 19 Nov (gd-main, competition sets only): language-aware pass. ABBR_LANGS = JSON {page_key: ISO 639-1 code}. Pages whose language is not
# Spanish get a language-specific instruction + few-shots and only the language-neutral filters (shape, initials incl. D./S., roman numerals,
# hyphenation fragments, accent/period-only); no formula table, no Spanish prior, no Don/Doña gender rules. Without ABBR_LANGS: BNE unchanged.
LANGS = json.load(open(os.environ['ABBR_LANGS'])) if os.environ.get('ABBR_LANGS') else {}
if LANGS: PROMPT_VERSION += '-lang1'
LANG_NAMES = dict(en='English', nl='Dutch', cs='Czech', de='German', fr='French', it='Italian', pt='Portuguese', pl='Polish', la='Latin', sv='Swedish',
                  da='Danish', no='Norwegian', fi='Finnish', hu='Hungarian', ro='Romanian', sk='Slovak', sl='Slovenian', hr='Croatian', ru='Russian', es='Spanish')
_FS = lambda line, exps: '"' + line + '" -> ' + json.dumps({'text': line, 'expansions': exps}, ensure_ascii=False)
_X = lambda i, ab, *c: dict(word_idx=i, abbr=ab, candidates=[dict(expansion=e, conf=v) for e, v in c])
FEW_LANG = {
    'en': [_FS('Mr. J. Smith, No. 4 Main St.', [_X(1, 'Mr.', ('Mister', 0.95)), _X(4, 'No.', ('Number', 0.9)), _X(7, 'St.', ('Street', 0.8), ('Saint', 0.3))]),
           _FS('Sold by Wm. Brown and Co. Boston', [_X(3, 'Wm.', ('William', 0.95)), _X(6, 'Co.', ('Company', 0.9))])],
    'nl': [_FS('Mej. A. de Vries, d. 4 Jan. jl.', [_X(1, 'Mej.', ('Mejuffrouw', 0.95)), _X(5, 'd.', ('den', 0.8)), _X(7, 'Jan.', ('Januari', 0.95)), _X(8, 'jl.', ('jongstleden', 0.9))]),
           _FS('Z.Ed. Heer Mr. P. Bakker, enz.', [_X(3, 'Mr.', ('Meester', 0.9)), _X(6, 'enz.', ('enzovoort', 0.95))])],
    'cs': [_FS('Dr. J. Novák, č. 12, str. 5', [_X(1, 'Dr.', ('Doktor', 0.95)), _X(4, 'č.', ('číslo', 0.95)), _X(6, 'str.', ('strana', 0.9))]),
           _FS('t. j. v Praze, atd.', [_X(1, 't.', ('to', 0.9)), _X(2, 'j.', ('jest', 0.9)), _X(5, 'atd.', ('a tak dále', 0.95))])],
    'de': [_FS('Hr. Dr. K. Müller, Nr. 5, u. s. w.', [_X(1, 'Hr.', ('Herr', 0.95)), _X(2, 'Dr.', ('Doktor', 0.95)), _X(6, 'Nr.', ('Nummer', 0.95)),
                                                     _X(8, 'u.', ('und', 0.9)), _X(9, 's.', ('so', 0.9)), _X(10, 'w.', ('weiter', 0.9))])],
    'fr': [_FS('Ste-Marie, art. 5, chap. II, etc.', [_X(3, 'art.', ('article', 0.95)), _X(5, 'chap.', ('chapitre', 0.95)), _X(7, 'etc.', ('et cetera', 0.9))])],
}
FEW_GENERIC = [_FS('A. B. Smith, Esq.', [])]   # personal initials are never expanded


def instr_for(lang):
    if not LANGS or lang in (None, 'es'): return INSTR3
    name = LANG_NAMES.get(lang, lang)
    few = '\n'.join(FEW_LANG.get(lang, []) + FEW_GENERIC + ['   (personal initials are NOT expanded)'])
    return (f"The page is in {name}. List the abbreviated words in this line and expand them according to {name} conventions and the line's context. "
            "For each, give up to 3 candidate expansions in " + name + ", most likely first, each with a confidence between 0 and 1. Do not change the text. "
            "Do not expand personal initials (a single capital letter + '.' before a name). Do not list words that are not abbreviations "
            "(an accent change is not an expansion).\nExamples (input line -> output):\n" + few + "\n"
            'Answer only with JSON of the form {"text":"...","expansions":[{"word_idx":1,"abbr":"...","candidates":[{"expansion":"...","conf":0.9}]}]}.')


def short_for(lang):
    """the per-line restatement of the task for the sysrepeat/systail layouts (the rules and examples are in the system message)"""
    lang_part = '' if not LANGS or lang in (None, 'es') else f" in {LANG_NAMES.get(lang, lang)}"
    return ("List the abbreviated words in this line. For each, give up to 3 candidate expansions" + lang_part + ", most likely first, each with a confidence "
            "between 0 and 1, following the rules and examples in the instructions. Answer only with the JSON.")


def dialog_prefix():
    """dialog layouts (19 Nov, Spanish/BNE only): INSTR3's few-shot examples as earlier user/assistant turns (the line + numbered words -> the JSON
    answer), so the per-line request shares a long fixed prefix with every other request (vLLM prefix cache)"""
    turns = []
    for ln in FEWSHOT3.splitlines()[1:]:
        m = re.match(r'"(.*?)" -> (\{.*\})(?:\s+\(.*\))?$', ln)
        if not m: continue
        words = m.group(1).split()
        turns += [{'role': 'user', 'content': f"This printed line reads: {m.group(1)}\nWords: " + ' '.join(f'{i + 1}:{w}' for i, w in enumerate(words))},
                  {'role': 'assistant', 'content': m.group(2)}]
    return turns


RULES3 = INSTR3.replace(FEWSHOT3, '')


# 19 Nov (Vicent, offline test): per-block layout. ABBR_PROMPT_LAYOUT=block, ABBR_BLOCK=N: up to N consecutive candidate lines of a page in one call;
# one user turn = the N numbered lines (each with its previous/next line and numbered words), then the full r5 rules + examples once, then the N crops
# stacked in one image, each labelled with its number; the constrained answer has exactly one r5-format entry per line, in order. Spanish pages only.
BLOCK = int(os.environ.get('ABBR_BLOCK', '10'))
if PROMPT_LAYOUT == 'block': PROMPT_VERSION += str(BLOCK)
COUNT_TOKENS = os.environ.get('ABBR_COUNT_TOKENS', '0') == '1' or PROMPT_LAYOUT != 'r5'


def block_instr(n):
    head = (f"Do the following for each of the {n} numbered lines above. The image shows their {n} crops stacked top to bottom in the same order, "
            "each labelled with its number on the left.\n")
    body = INSTR3[:INSTR3.rindex('Answer only with JSON')]
    return (head + body + 'Answer only with JSON of the form {"lines":[{"line":1,"text":"...","expansions":[{"word_idx":1,"abbr":"...","candidates":'
            '[{"expansion":"...","conf":0.9}]}]}, ...]} with exactly one entry per numbered line, in order; "word_idx" counts the words of that line.')


def block_re(n):
    """one pattern for every block (compiled once by the structured-output backend): 1..BLOCK entries "{"line": k, <r5 answer>}"; split_block checks
    that there are exactly n entries numbered 1..n. Whitespace runs up to 24: the nested answer is pretty-printed deeper than r5's (r5's 6 truncated
    the indentation and forced empty lists)"""
    one = (r'\{' + _W + r'"line"' + _W + ':' + _W + r'[0-9]{1,2}' + _W + ',' + _W + r'"text"' + _W + ':' + _W + _S + _W + ',' + _W + r'"expansions"' + _W + ':'
           + _W + r'\[' + _W + r'(' + _E3 + r'(' + _W + ',' + _W + _E3 + r'){0,19})?' + _W + r'\]' + _W + r'\}')
    return (r'\{' + _W + r'"lines"' + _W + ':' + _W + r'\[' + _W + one + r'(' + _W + ',' + _W + one + r'){0,' + str(max(1, BLOCK) - 1) + r'}' + _W + r'\]' + _W + r'\}').replace(_W, r'[ \n]{0,24}')


def stack_crops(crops):
    hs = sorted(c.size[1] for c in crops); fs = max(14, min(48, int(0.7 * hs[len(hs) // 2]))); lab = 2 * fs + 12; gap = max(6, fs // 2)
    W = lab + max(c.size[0] for c in crops); H = sum(c.size[1] for c in crops) + gap * (len(crops) + 1)
    out = Image.new('RGB', (W, H), (255, 255, 255)); d = ImageDraw.Draw(out); font = ImageFont.load_default(size=fs); y = gap
    for k, c in enumerate(crops):
        out.paste(c, (lab, y)); d.text((4, y + max(0, (c.size[1] - fs) // 2)), str(k + 1), fill=(200, 0, 0), font=font); y += c.size[1] + gap
    return out


def split_block(c, n):
    """block answer -> n per-line shims (text = that line's entry, pieces_ = its token pieces clipped to the entry) or None where unparsable"""
    spans = []; pos = 0
    for p_, lp in pieces(c): spans.append((pos, pos + len(p_), lp)); pos += len(p_)
    ms = list(re.finditer(r'\{[ \n]{0,24}"line"[ \n]{0,24}:[ \n]{0,24}([0-9]+)', c.text)); starts = [m.start() for m in ms]
    if [int(m.group(1)) for m in ms] != list(range(1, n + 1)): return [None] * n
    out = []
    for s0 in starts:
        try: _, e = json.JSONDecoder().raw_decode(c.text, s0)
        except Exception: out.append(None); continue
        out.append(SimpleNamespace(text=c.text[s0:e], pieces_=[(c.text[max(a, s0):min(b, e)], lp) for a, b, lp in spans if a < e and b > s0]))
    return out


def non_es(key): return bool(LANGS) and LANGS.get(key) not in (None, 'es')


SCHEMA = os.environ.get('ABBR_SCHEMA', 'r5')   # 'notext': the answer JSON has no "text" echo of the line (fewer generated tokens; must be re-validated)
if SCHEMA == 'notext':
    ALT_RE = r'\{' + _W + r'"expansions"' + _W + ':' + _W + r'\[' + _W + r'(' + _E3 + r'(' + _W + ',' + _W + _E3 + r'){0,19})?' + _W + r'\]' + _W + r'\}'
    INSTR3 = re.sub(r'\{"text":"(?:[^"\\]|\\.)*",', '{', INSTR3)
    PROMPT_VERSION += '-notext'




def page_lines(root):
    """[dict(id, poly, words, box, strs)] in document order, stamp blocks excluded (watermark lines are not text to expand)"""
    L = []
    for tb in root.iter():
        if qn(tb) != 'TextBlock' or (tb.get('TYPE') or '').lower() == 'stamp': continue
        for tl in tb:
            if qn(tl) != 'TextLine': continue
            pe = [e for e in tl.iter() if qn(e) == 'Polygon']; strs = [x for x in tl if qn(x) == 'String']
            L.append(dict(id=tl.get('ID'), poly=[tuple(map(float, p.split(','))) for p in pe[0].get('POINTS').split()] if pe else None,
                          words=[x.get('CONTENT', '') for x in strs], strs=strs, box=[int(float(tl.get(k) or 0)) for k in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')]))
    hs = [l['box'][3] for l in L if l['box'][3] > 0]; med = float(np.median(hs)) if hs else 0
    for n, l in enumerate(L):
        l['text'] = ' '.join(l['words']); l['prev'] = ' '.join(L[n - 1]['words']) if n else ''; l['next'] = ' '.join(L[n + 1]['words']) if n + 1 < len(L) else ''
    return L, med


def line_crop(im, l, med):
    if not l['poly'] or len(l['poly']) < 3: return None
    if med and l['box'][3] > TALL * med:
        x, y, w, h = l['box']; m = int(TALL_WIDEN * h); return im.crop((max(0, x - m), max(0, y - PAD), min(im.size[0], x + w + m), min(im.size[1], y + h + PAD + 1)))
    return crop(im, l['poly'])


def formulas(key, l, FORM):
    if non_es(key): return   # Spanish formula table: Spanish pages only
    w_ = l['words']
    for i0 in range(len(w_)):
        for seq, exp in FORMULAS:
            caps = all(re.fullmatch(r'[A-Z]\.', x) for x in seq)
            nb = [w_[i0 - 1] if i0 else '', w_[i0 + len(seq)] if i0 + len(seq) < len(w_) else '']
            if caps and any(re.fullmatch(r'[A-Z]\.[,;:]?', x) for x in nb): continue
            if [x.rstrip(',;:)') for x in w_[i0:i0 + len(seq)]] == seq:
                for k_, e_ in enumerate(exp): FORM.setdefault((key, l['id'], i0 + k_), e_)
                break


def decide(key, l, c, FORM, st):
    """pilots5.py's per-line logic -> [(word_idx, abbr, [[expansion, wc], ...], gender_tag)]"""
    words = l['words']; out = []
    try: d = json.loads(c.text)
    except Exception: st['json_unparsed'] += 1; return out
    pc = pieces(c); spans = []; pos = 0
    for p_, lp in pc: spans.append((pos, pos + len(p_), lp)); pos += len(p_)
    vals = list(re.finditer(r'"expansion"\s*:\s*"((?:[^"\\]|\\.)*)"', c.text)); vi = 0
    for e in d.get('expansions') or []:
        st['abbr_proposed'] += 1; cl = []
        for cnd in e.get('candidates') or []:
            m = vals[vi] if vi < len(vals) else None; vi += 1
            lps = [lp for s0, s1, lp in spans if m and s0 < m.end(1) and s1 > m.start(1)]
            cl.append([(cnd.get('expansion') or '').strip(), min(math.exp(v) for v in lps) if lps else 0.0])
        try: wi = int(e.get('word_idx', 0)) - 1
        except Exception: wi = -1
        ab = e.get('abbr', ''); why = None
        if not (0 <= wi < len(words)) or words[wi] != ab: why = 'abbr_mismatch'
        elif not SHAPE.match(ab): why = 'shape'
        elif INITIAL.match(ab) and (non_es(key) or ab not in ('D.', 'S.')) and wi + 1 < len(words) and words[wi + 1][:1].isupper(): why = 'initial'
        elif wi == 0 and ab[:1].islower() and l['prev'].rstrip().endswith(('-', '¬')): why = 'fragment'
        elif ROMAN.match(ab): why = 'roman'
        elif wi == len(words) - 1 and (l['next'] or '')[:1].islower(): why = 'line_end_fragment'
        if why: st['rejected'][why] = st['rejected'].get(why, 0) + 1; continue
        cands = [[x, wc] for x, wc in cl if x and fold(x) != fold(ab) and fold(x).strip('.') != fold(ab).rstrip('.')]
        if non_es(key):   # 19 Nov, competition sets: format hygiene -- no explanations '(...)', no echo of the abbreviation + context, no trailing period
            cands = [[x.rstrip('.').strip(), wc] for x, wc in cands if '(' not in x and ')' not in x and not x.startswith(ab + ' ')]
            cands = [c_ for c_ in cands if c_[0] and fold(c_[0]) != fold(ab).rstrip('.')]
        fx = FORM.get((key, l['id'], wi))
        if fx:
            m_ = next((c_ for c_ in cands if fold(c_[0]) == fold(fx)), None); top_ = max([c_[1] for c_ in cands] or [0.95])
            if m_: cands.remove(m_)
            cands.insert(0, [fx, max(0.95, top_)])
        px = None if non_es(key) else std_lookup(ab)   # Spanish prior: Spanish pages only
        if px and not fx:
            m_ = next((c_ for c_ in cands if fold(c_[0]) == fold(px)), None)
            if m_: m_[1] = max(m_[1], 0.7)
            else: cands.append([px, 0.7])
        nxt = words[wi + 1] if wi + 1 < len(words) else (l['next'].split()[0] if l['next'].split() else '')
        cands, g = gender_adjust(ab, nxt, l['text'], cands) if not (fx or non_es(key)) else (cands, '')
        seen = set(); cc = []
        for x, wc in sorted(cands, key=lambda z: -z[1]):
            if fold(x) in seen: continue
            seen.add(fold(x)); cc.append([x, round(wc, 4)])
        if cc: out.append((wi, ab, cc, g))
    return out


def main():
    ap = argparse.ArgumentParser(); ap.add_argument('shard_dir'); ap.add_argument('--parquet'); ap.add_argument('--theme'); ap.add_argument('--images')
    a = ap.parse_args(); od = a.shard_dir; t0 = time.time()
    st = dict(ok=False, prompt_version=PROMPT_VERSION, min_wc=MIN_WC, pages=0, abbr_lines_called=0, abbr_words=0, expansions=0, abbr_failures=0,
              json_unparsed=0, abbr_proposed=0, formula_only_words=0, rejected={}, gender={}, error=None)
    try:
        files = {os.path.basename(f)[:-9]: f for f in sorted(glob.glob(f'{od}/*.alto.xml'))}; st['pages'] = len(files)
        def images():
            if a.images:
                for k in files:
                    g = glob.glob(f'{a.images}/{k}.*')
                    if g: yield k, open(g[0], 'rb').read()
                return
            import pyarrow.parquet as pq
            pf = pq.ParquetFile(a.parquet)
            for rg in range(pf.num_row_groups):
                for r in pf.read_row_group(rg, columns=['image', 'issue_uuid', 'page']).to_pylist():
                    k = f"{a.theme}__{r['issue_uuid']}__p{int(r['page']):04d}"
                    if k in files: yield k, r['image']['bytes']
        sp = SamplingParams(temperature=0.0, max_tokens=600, logprobs=0, structured_outputs=StructuredOutputsParams(regex=ALT_RE))
        trees = {}; plan = {}; buf = []; FORM = {}; done = set()
        import concurrent.futures as cf
        ex = cf.ThreadPoolExecutor(INFLIGHT); pending = []
        def collect(item):
            items, fut = item; outs = fut.result()
            for (key, l), o in zip(items, outs):
                if COUNT_TOKENS: st['prompt_tokens'] = st.get('prompt_tokens', 0) + len(o.prompt_token_ids or []); st['gen_tokens'] = st.get('gen_tokens', 0) + len(o.outputs[0].token_ids or [])
                if os.environ.get('ABBR_DUMP'): open(os.environ['ABBR_DUMP'], 'a').write(json.dumps(dict(key=key, lines=[x['id'] for x in l] if isinstance(l, list) else l['id'], text=o.outputs[0].text), ensure_ascii=False) + '\n')
                if isinstance(l, list):   # block layout
                    for l_, sh in zip(l, split_block(o.outputs[0], len(l))):
                        if sh is None: st['json_unparsed'] += 1; continue
                        for wi, ab, cc, g in decide(key, l_, sh, FORM, st):
                            if g: st['gender'][g] = st['gender'].get(g, 0) + 1
                            plan.setdefault(key, []).append((l_, wi, ab, cc, g))
                    continue
                for wi, ab, cc, g in decide(key, l, o.outputs[0], FORM, st):
                    if g: st['gender'][g] = st['gender'].get(g, 0) + 1
                    plan.setdefault(key, []).append((l, wi, ab, cc, g))
        YIELD = [p for p in os.environ.get('ABBR_YIELD_TO', '').split('|') if p]   # backfill: wait while the new-shard client uses vLLM
        OFF = [int(x) for x in os.environ.get('ABBR_YIELD_OFF_HOURS', '0-7').split('-')] if os.environ.get('ABBR_YIELD_OFF_HOURS', '0-7') else None
        LORA = os.environ.get('ABBR_LORA_DIR', '')
        def training_running():   # 19 Nov (Vicent): yield only while a training process from ABBR_LORA_DIR is running (GPU shared with it)
            if not LORA: raise SystemExit('abbr_pass: YIELD_ONLY_WHILE_TRAINING=1 needs ABBR_LORA_DIR (the training directory whose processes the pass yields to); set it or YIELD_ONLY_WHILE_TRAINING=0')
            for d in os.listdir('/proc'):
                if d.isdigit():
                    try:
                        if open(f'/proc/{d}/cmdline', 'rb').read().split(b'\0')[0].startswith(LORA.encode()): return True
                    except Exception: pass
            return False
        def busy():   # 18 Nov (Vicent): night slot -- no yielding between OFF[0]:00 and OFF[1]:00 local time
            if OFF and OFF[0] <= time.localtime().tm_hour < OFF[1]: return False
            if os.environ.get('YIELD_ONLY_WHILE_TRAINING', '1') == '1' and not training_running(): return False
            for d in os.listdir('/proc'):
                if not d.isdigit() or int(d) == os.getpid(): continue
                try: c = open(f'/proc/{d}/cmdline', 'rb').read().replace(b'\0', b' ').decode(errors='ignore')
                except Exception: continue
                if any(p in c for p in YIELD): return True
            return False
        def flush():   # chunks go to the service in the background (INFLIGHT at a time) while the next pages are decoded and cropped
            if not buf: return
            if YIELD:
                w0 = time.time()
                while busy(): time.sleep(20)
                st['yield_wait_s'] = round(st.get('yield_wait_s', 0) + time.time() - w0, 1)
            pending.append(([(b[0], b[1]) for b in buf], ex.submit(llm.chat, [b[2] for b in buf], [b[3] if len(b) > 3 else sp for b in buf]))); buf.clear()
            while len(pending) > INFLIGHT: collect(pending.pop(0))
        npg = 0
        for key, data in images():
            if key in done: continue
            done.add(key); tree = ET.parse(files[key]); trees[key] = tree
            L, med = page_lines(tree.getroot()); im = None; pagec = []
            for l in L:
                if not any(SHAPE.match(w) for w in l['words']): continue
                if im is None: im = open_rgb(data, key)[0]   # 21 Nov: tolerant decode
                cr = line_crop(im, l, med)
                if cr is None: continue
                formulas(key, l, FORM)
                numbered = ' '.join(f'{i + 1}:{w}' for i, w in enumerate(l['words']))
                prompt = f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}\n\n" + instr_for(LANGS.get(key))
                msgs = None
                if PROMPT_LAYOUT == 'block' and not non_es(key):
                    pagec.append((l, cr, f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}")); continue
                if PROMPT_LAYOUT == 'sysfirst':   # 19 Nov candidate: the fixed instruction as the system message (shared prefix), the line's text + crop as the user turn
                    var = f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}"
                    msgs = [{'role': 'system', 'content': instr_for(LANGS.get(key))}, {'role': 'user', 'content': [{'type': 'text', 'text': var}, {'type': 'image_pil', 'image_pil': cr}]}]
                elif PROMPT_LAYOUT == 'instrfirst':   # 19 Nov candidate: same user turn, instruction text first, then the line's text, then the crop
                    var = f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}"
                    msgs = [{'role': 'user', 'content': [{'type': 'text', 'text': instr_for(LANGS.get(key)) + '\n\n' + var}, {'type': 'image_pil', 'image_pil': cr}]}]
                elif PROMPT_LAYOUT in ('sysrepeat', 'systail'):   # 19 Nov candidates: full instruction (rules + few-shots) as the system message = shared prefix;
                    # sysrepeat: user turn = line text, then a short restatement of the task (as r5: text -> task -> crop); systail: line text, crop, then the short task
                    var = f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}"
                    sys_m = {'role': 'system', 'content': instr_for(LANGS.get(key))}
                    if PROMPT_LAYOUT == 'sysrepeat': uc = [{'type': 'text', 'text': var + '\n\n' + short_for(LANGS.get(key))}, {'type': 'image_pil', 'image_pil': cr}]
                    else: uc = [{'type': 'text', 'text': var}, {'type': 'image_pil', 'image_pil': cr}, {'type': 'text', 'text': short_for(LANGS.get(key))}]
                    msgs = [sys_m, {'role': 'user', 'content': uc}]
                elif PROMPT_LAYOUT in ('dialog', 'dialogrules') and not non_es(key):
                    # dialog: system = rules (no examples), examples as turns, user = line text + short task + crop
                    # dialogrules: system = rules, examples as turns, user = line text + the rules again (as r5: text -> instruction -> crop)
                    var = f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}"
                    tail = short_for(None) if PROMPT_LAYOUT == 'dialog' else RULES3
                    msgs = [{'role': 'system', 'content': RULES3}] + dialog_prefix() + [{'role': 'user', 'content': [{'type': 'text', 'text': var + '\n\n' + tail}, {'type': 'image_pil', 'image_pil': cr}]}]
                elif PROMPT_LAYOUT in ('rulessys', 'rulesuser') and not non_es(key):
                    # 19 Nov (Vicent): rules (incl. gender + answer format, 226 tokens) first = cacheable prefix, then the crop, then the line text, then the
                    # few-shot examples (471 tokens) right before the answer. rulessys: rules as the system message; rulesuser: rules at the start of the user turn
                    var = f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}"
                    tailc = [{'type': 'image_pil', 'image_pil': cr}, {'type': 'text', 'text': var + '\n\n' + FEWSHOT3}]
                    msgs = ([{'role': 'system', 'content': RULES3}, {'role': 'user', 'content': tailc}] if PROMPT_LAYOUT == 'rulessys'
                            else [{'role': 'user', 'content': [{'type': 'text', 'text': RULES3 + '\n\n'}] + tailc}])
                if msgs is not None: buf.append((key, l, msgs)); st['abbr_lines_called'] += 1; continue
                if PROMPT_LAYOUT == 'cachefirst':   # fixed instructions first (vLLM prefix cache), then the crop, then the line-specific text
                    var = f"Previous line: {l['prev']}\nNext line: {l['next']}\nThis printed line reads: {l['text']}\nWords: {numbered}"
                    content = [{'type': 'text', 'text': INSTR3 + '\n\n'}, {'type': 'image_pil', 'image_pil': cr}, {'type': 'text', 'text': var}]
                else: content = [{'type': 'text', 'text': prompt}, {'type': 'image_pil', 'image_pil': cr}]
                buf.append((key, l, [{'role': 'user', 'content': content}])); st['abbr_lines_called'] += 1
                # formula-only words on this line (the model may not list them)
            for i0 in range(0, len(pagec), max(1, BLOCK)):
                ch = pagec[i0:i0 + BLOCK]; n_ = len(ch)
                txt = '\n\n'.join(f'[{k + 1}]\n{v}' for k, (_, _, v) in enumerate(ch)) + '\n\n' + block_instr(n_)
                msgs = [{'role': 'user', 'content': [{'type': 'text', 'text': txt}, {'type': 'image_pil', 'image_pil': stack_crops([c_ for _, c_, _ in ch])}]}]
                spb = SamplingParams(temperature=0.0, max_tokens=300 * n_ + 100, logprobs=0, structured_outputs=StructuredOutputsParams(regex=block_re(n_)))
                buf.append((key, [l_ for l_, _, _ in ch], msgs, spb)); st['abbr_lines_called'] += n_; st['abbr_calls'] = st.get('abbr_calls', 0) + 1
            npg += 1
            if npg % CHUNK == 0: flush()
        flush()
        while pending: collect(pending.pop(0))
        ex.shutdown()
        missing = set(files) - done
        if missing: raise RuntimeError(f'{len(missing)} pages without an image, e.g. {sorted(missing)[:2]}')
        # formula words the model did not list
        for key, tree in trees.items():
            have = {(l['id'], wi) for l, wi, *_ in plan.get(key, [])}
            for l in page_lines(tree.getroot())[0]:
                for wi, w_ in enumerate(l['words']):
                    if (key, l['id'], wi) in FORM and (l['id'], wi) not in have:
                        plan.setdefault(key, []).append((l, wi, w_, [[FORM[(key, l['id'], wi)], 0.95]], 'formula_only')); st['formula_only_words'] += 1
        # write (all model calls done): ALTERNATIVEs under the String, rank order, WC >= MIN_WC
        recs = []; touched = []
        for key, items in plan.items():
            n_add = 0
            for l, wi, ab, cc, g in items:
                kept = [(x, wc) for x, wc in cc if wc >= MIN_WC]
                if not kept: continue
                s_ = l['strs'][wi]; ns = s_.tag[1:].split('}')[0]
                if s_.get('CONTENT') != ab: st['write_mismatch'] = st.get('write_mismatch', 0) + 1; continue   # never write on a mismatch
                anchor = [i for i, ch in enumerate(s_) if qn(ch) == 'Glyph']
                for x, wc in kept:
                    alt = ET.Element(f'{{{ns}}}ALTERNATIVE'); alt.set('PURPOSE', f'qwen-expansion WC={wc:.2f}'); alt.text = x
                    if anchor: s_.insert(anchor[0], alt); anchor[0] += 1
                    else: s_.append(alt)
                    n_add += 1
                st['abbr_words'] += 1; st['expansions'] += len(kept)
                recs.append(dict(page_key=key, line_id=l['id'], word_idx=wi, string_id=s_.get('ID'), abbr=ab, expansions=[[x, round(wc, 3)] for x, wc in kept], gender=g))
            if n_add: trees[key].write(files[key] + '.abbrtmp', encoding='utf-8', xml_declaration=True); touched.append(files[key])
        for p_ in touched: os.replace(p_ + '.abbrtmp', p_)   # all-or-nothing: temp files first, then rename
        with open(f'{od}/abbr_expansions.jsonl', 'w') as f:
            for r in recs: f.write(json.dumps(r, ensure_ascii=False) + '\n')
        st['ok'] = True
    except Exception as e:
        st['error'] = f'{type(e).__name__}: {str(e)[:300]}'; st['abbr_failures'] += 1; traceback.print_exc()
        for p_ in glob.glob(f'{od}/*.abbrtmp'): os.remove(p_)
    st['wall_s'] = round(time.time() - t0, 1); st['s_per_page'] = round(st['wall_s'] / max(1, st['pages']), 3)
    st['expansions_per_page'] = round(st['expansions'] / max(1, st['pages']), 2)
    json.dump(st, open(f'{od}/abbr_stats.json', 'w'), indent=1, ensure_ascii=False); print('ABBR', json.dumps(st, ensure_ascii=False), flush=True)
    sys.exit(0 if st['ok'] else 1)


if __name__ == '__main__':
    main()
