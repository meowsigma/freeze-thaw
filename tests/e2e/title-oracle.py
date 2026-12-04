"""Execute the exact cold-start ranking expression from the read-only Python reference."""
import ast
import difflib
import json
from pathlib import Path

reference = Path.home() / '.local/bin/window-layout'
tree = ast.parse(reference.read_text(), filename=str(reference))
norm = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == 'norm_title')
rank = next(n.value for n in ast.walk(tree) if isinstance(n, ast.Assign)
            and any(isinstance(t, ast.Name) and t.id == 'pairs' for t in n.targets)
            and any(isinstance(x, ast.Attribute) and x.attr == 'SequenceMatcher' for x in ast.walk(n)))
ns = {'difflib': difflib}
exec(compile(ast.Module(body=[norm], type_ignores=[]), str(reference), 'exec'), ns)
expr = compile(ast.Expression(rank), str(reference), 'eval')
for case in json.loads(Path(__file__).with_name('title-pairs.json').read_text()):
    ns.update(saved=[{'title': x} for x in case['saved']], want=list(range(len(case['saved']))),
              fresh=[a for a, _ in case['live']], titles=dict(case['live']))
    got = {}
    for score, _, n, address in eval(expr, ns):
        if n not in got and address not in got.values():
            got[n] = address
    actual = [ns['fresh'].index(got[i]) if i in got else None for i in ns['want']]
    assert actual == case['expected'], (case, actual)
    print(f'Python cold-start title ranking: {actual}')
