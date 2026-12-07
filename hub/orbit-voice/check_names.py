"""Fail if wake.py calls a name it never defines.

Exists because three separate edits to this file used index-based region replacement and silently
swallowed a function each time — `blink()` once and `decide()` twice. Each shipped, and each broke
the room in a way only speaking into the microphone would reveal.
"""
import ast, sys
src = open(sys.argv[1]).read()
tree = ast.parse(src)
known = set(dir(__builtins__)) | {
    "int","float","str","len","max","min","sum","open","print","range","bool","sorted","list",
    "dict","set","abs","round","enumerate","zip","type","isinstance","getattr","repr","next",
    "any","all","tuple","bytes","map","filter","id","hash","iter","vars","dir"}
for n in ast.walk(tree):
    if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)):
        known.add(n.name)
        a = n.args
        for arg in (*a.posonlyargs, *a.args, *a.kwonlyargs,
                    *( [a.vararg] if a.vararg else [] ), *( [a.kwarg] if a.kwarg else [] )):
            known.add(arg.arg)
    elif isinstance(n, ast.Lambda):
        for arg in (*n.args.posonlyargs, *n.args.args, *n.args.kwonlyargs):
            known.add(arg.arg)
    elif isinstance(n, ast.Assign):
        known |= {t.id for t in n.targets if isinstance(t, ast.Name)}
    elif isinstance(n, (ast.For, ast.comprehension)):
        tgt = n.target
        known |= {x.id for x in ast.walk(tgt) if isinstance(x, ast.Name)}
    elif isinstance(n, ast.Import):
        known |= {(x.asname or x.name).split(".")[0] for x in n.names}
    elif isinstance(n, ast.ImportFrom):
        known |= {(x.asname or x.name) for x in n.names}
    elif isinstance(n, ast.withitem) and isinstance(n.optional_vars, ast.Name):
        known.add(n.optional_vars.id)
    elif isinstance(n, ast.ExceptHandler) and n.name:
        known.add(n.name)

called = {n.func.id for n in ast.walk(tree) if isinstance(n, ast.Call) and isinstance(n.func, ast.Name)}
missing = sorted(called - known)
print("  defined: %d   calls checked: %d   missing: %s" % (len(known), len(called), missing or "none"))
sys.exit(1 if missing else 0)
