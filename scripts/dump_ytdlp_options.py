"""Dump yt-dlp's optparse option table as JSON. Usage: python -I dump_opts.py <yt-dlp checkout> <out.json>"""
import json
import sys

sys.path.insert(0, sys.argv[1])
from yt_dlp.options import create_parser  # noqa: E402

parser = create_parser()
out = []
for group in [None, *parser.option_groups]:
    opts = parser.option_list if group is None else group.option_list
    for o in opts:
        const = o.const
        if o.callback_kwargs and 'value' in o.callback_kwargs:
            const = o.callback_kwargs['value']
        try:
            json.dumps(const)
        except TypeError:
            const = repr(const)
        out.append({
            'group': group.title if group else 'General',
            'names': o._short_opts + o._long_opts,
            'dest': o.dest,
            'action': o.action,
            'takes_value': bool(o.takes_value()),
            'nargs': o.nargs,
            'metavar': o.metavar,
            'const': const,
            'callback': getattr(o.callback, '__name__', None),
            'callback_kwargs': {k: v for k, v in (o.callback_kwargs or {}).items() if isinstance(v, (str, int, bool, type(None)))},
            'help': o.help if isinstance(o.help, str) else None,
        })

print('allow_interspersed_args', parser.allow_interspersed_args, file=sys.stderr)
print('abbrev check:', hasattr(parser, '_match_long_opt'), file=sys.stderr)
with open(sys.argv[2], 'w', encoding='utf-8') as f:
    json.dump(out, f, indent=1)
print(len(out), 'options', file=sys.stderr)
