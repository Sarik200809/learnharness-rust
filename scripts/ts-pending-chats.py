#!/usr/bin/env python3
"""Write chats cut right after a posed question (golden teaching chat), so the
TS app shows its question dock. Usage: ts-pending-chats.py <golden-chat.json> <chats-dir>"""
import json, sys
src, out = sys.argv[1], sys.argv[2]
d = json.load(open(src))
for name, cut in [("pendingprobe", 13), ("pendingrecall", 22), ("pendingquiz", 48), ("pendingexplain", 67), ("pendingask", 10)]:
    r = dict(d)
    r["id"] = f"chat_{name}_00000001"
    r["title"] = f"Pending question ({name[7:]})"
    r["messages"] = d["messages"][:cut]
    r.pop("turns", None)
    json.dump(r, open(f"{out}/{r['id']}.json", "w"), indent="\t", ensure_ascii=False)
    print("wrote", r["id"], len(r["messages"]))
