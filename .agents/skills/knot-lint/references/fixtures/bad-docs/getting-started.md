# Getting Started (fixture — bad)

## Install the skills

```bash
for skill in knot-init knot-start knot-create knot-dispatch; do
  mkdir -p ~/.agents/skills-library/$skill
  cp -r knot/.agents/skills/$skill/. ~/.agents/skills-library/$skill/
done
```

Verify with:

```bash
for skill in knot-init knot-start; do
  diff knot/.agents/skills/$skill/SKILL.md \
       ~/.agents/skills-library/$skill/SKILL.md && echo "$skill: OK"
done
```
