import importlib.util, os

spec = importlib.util.spec_from_file_location('cs', os.path.join(os.path.dirname(__file__), '..', '..', 'oracle', 'compare_shipped.py'))
CS = importlib.util.module_from_spec(spec); spec.loader.exec_module(CS)

def alto(x=10, text='Hola mundo'):
    return (f'<alto xmlns="http://www.loc.gov/standards/alto/ns-v4#"><Layout><Page><PrintSpace><TextBlock ID="b1" HPOS="0" VPOS="0" WIDTH="100" HEIGHT="50">'
            f'<TextLine ID="l1" HPOS="{x}" VPOS="5" WIDTH="80" HEIGHT="10"><String CONTENT="{text.split()[0]}"/><String CONTENT="{text.split()[1]}"/></TextLine>'
            '</TextBlock></PrintSpace></Page></Layout></alto>')

def run(ours, shipped=alto(), **kw):
    return CS.compare({'p': ours}, {'p': shipped}, **kw)

def test_identical():
    r = run(alto()); assert r['ok'] and r['mean_cer'] == 0

def test_shifted_bbox_fails_unless_tolerated():
    r = run(alto(x=12)); assert not r['ok'] and r['pages']['p']['line_bbox_diffs'] == ['l1']
    assert run(alto(x=12), tol=2)['ok']

def test_text_change_is_judged_by_cer():
    r = run(alto(text='Hola mundo'), alto(text='Hola mundi')); assert abs(r['mean_cer'] - 0.1) < 1e-9 and not r['ok']  # 1 edit in 10 chars
    assert run(alto(text='Hola mundo'), alto(text='Hola mundi'), max_cer=0.2)['ok']

def test_missing_page_and_line():
    assert not CS.compare({}, {'p': alto()})['ok']
    r = run(alto().replace('l1', 'l2')); assert r['pages']['p']['missing_lines'] == ['l1'] and r['pages']['p']['extra_lines'] == ['l2']
