# source: archAIc printed-docs pipeline, runners/bne/services/vllm_client.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Client for the persistent vLLM OpenAI server that mimics vllm.LLM.chat()'s return shape, so qwen_lines.py / describe_shard.py keep their
post-processing unchanged. Same prompts; sampling from the vllm.SamplingParams objects (temperature, max_tokens, logprobs, structured_outputs regex);
images sent as lossless PNG data URLs (pixel-identical); token ids via return_tokens_as_token_ids, sampled-token logprobs via logprobs=true.
The server runs with --generation-config vllm, so no model generation_config defaults are mixed in (as in the offline path)."""
import io, os, json, base64, urllib.request, concurrent.futures as cf
from types import SimpleNamespace


class ServiceLLM:
    def __init__(self, url, model, conc=int(os.environ.get('SERVICE_CONC', '256'))):
        self.url = url.rstrip('/') + '/v1/chat/completions'; self.model = model; self.conc = conc; self._tok = None

    def get_tokenizer(self):
        if self._tok is None:
            from transformers import AutoTokenizer
            self._tok = AutoTokenizer.from_pretrained(self.model)
        return self._tok

    @staticmethod
    def _msg(messages):
        out = []
        for m in messages:
            c = m['content']
            if isinstance(c, list):
                cc = []
                for it in c:
                    if it.get('type') == 'image_pil':
                        b = io.BytesIO(); it['image_pil'].save(b, 'PNG'); cc.append({'type': 'image_url', 'image_url': {'url': 'data:image/png;base64,' + base64.b64encode(b.getvalue()).decode()}})
                    else: cc.append(it)
                out.append({'role': m['role'], 'content': cc})
            else: out.append(m)
        return out

    def _one(self, messages, sp):
        body = {'model': self.model, 'messages': self._msg(messages), 'temperature': sp.temperature, 'max_tokens': sp.max_tokens, 'n': 1,
                'logprobs': True, 'top_logprobs': 0, 'return_tokens_as_token_ids': True}
        so = getattr(sp, 'structured_outputs', None)
        if so is not None and getattr(so, 'regex', None): body['structured_outputs'] = {'regex': so.regex}
        last = None
        for attempt in range(5):
            try:
                req = urllib.request.Request(self.url, data=json.dumps(body).encode(), headers={'Content-Type': 'application/json'})
                r = json.load(urllib.request.urlopen(req, timeout=900)); break
            except Exception as e:
                last = e; import time; time.sleep(5 * (attempt + 1))
        else: raise RuntimeError(f'vLLM service request failed: {last!r}')
        ch = r['choices'][0]; content = (ch.get('logprobs') or {}).get('content') or []
        ids = [int(t['token'].split(':', 1)[1]) for t in content]
        lps = [{tid: SimpleNamespace(logprob=t['logprob'])} for tid, t in zip(ids, content)]
        out = SimpleNamespace(text=ch['message']['content'] or '', token_ids=ids, logprobs=lps, finish_reason=ch.get('finish_reason'))
        return SimpleNamespace(outputs=[out], prompt_token_ids=[0] * int((r.get('usage') or {}).get('prompt_tokens', 0)))

    def _score(self, messages, text, im_start=151644):
        """prompt logprobs of an existing assistant turn: messages + {'role': 'assistant', 'content': text}, continue_final_message, max_tokens 1.
        Returns (ids, logprobs) of the assistant-turn tokens only (after the last <|im_start|>assistant\n)."""
        body = {'model': self.model, 'messages': self._msg(messages) + [{'role': 'assistant', 'content': text}], 'max_tokens': 1, 'temperature': 0.0,
                'prompt_logprobs': 0, 'add_generation_prompt': False, 'continue_final_message': True, 'return_token_ids': True}
        last = None
        for attempt in range(5):
            try:
                req = urllib.request.Request(self.url, data=json.dumps(body).encode(), headers={'Content-Type': 'application/json'})
                r = json.load(urllib.request.urlopen(req, timeout=900)); break
            except Exception as e:
                last = e; import time; time.sleep(5 * (attempt + 1))
        else: raise RuntimeError(f'vLLM service request failed: {last!r}')
        ids = r['prompt_token_ids']; pl = r['prompt_logprobs']
        st = max(i for i, t in enumerate(ids) if t == im_start) + 3   # <|im_start|> assistant \n
        lps = []
        for i in range(st, len(ids)):
            d = pl[i] or {}; v = d.get(str(ids[i])); lps.append(float(v['logprob']) if v else None)
        return ids[st:], lps

    def score(self, messages_list, texts):
        with cf.ThreadPoolExecutor(self.conc) as ex:
            return list(ex.map(lambda a: self._score(*a), zip(messages_list, texts)))

    def chat(self, messages_list, params, use_tqdm=False):
        ps = params if isinstance(params, list) else [params] * len(messages_list)
        with cf.ThreadPoolExecutor(self.conc) as ex:
            return list(ex.map(lambda a: self._one(*a), zip(messages_list, ps)))
