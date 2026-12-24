# Explain a mechanism

Identify what stays fixed, what changes and what the reader will see as a consequence. Keep one frame of reference while varying the cause. Show the main result at the starting position. For physical or spatial relationships start with [drawing](drawing.md).

For a sequence, use a few stage names and put the changing explanation in one place. This works without a program.

```json
{
  "layout": "<Tabs id=\"stage\" label=\"Water cycle\" options=\"Evaporation|Cooling|Rain\" value=\"Cooling\"/><Text when=\"stage\" equals=\"Evaporation\">Heat turns liquid water into vapor.</Text><Text when=\"stage\" equals=\"Cooling\">As air cools, vapor condenses into tiny drops.</Text><Text when=\"stage\" equals=\"Rain\">Drops grow heavy enough to fall.</Text>"
}
```

For a bare outline without annotations, use adjacent paths to place related strokes in one shared frame. Use short labels. Draw the main shape first, followed by reference marks. Coordinates run from 0 to 100, downward along the vertical axis. Leave a margin and keep the coordinate frame stable. Separate unrelated figures with headings or sections. Older readers can show the paths separately, so give the relationship in words too. Here the slider changes the peak and the altitude together while keeping the base fixed.

```json
{
  "layout": "<Slider id=\"height\" label=\"Peak height\" min=\"0\" max=\"80\" step=\"5\" value=\"40\"/><Path label=\"Cross section at a fixed width\" source=\"outline\"/><Path label=\"Altitude\" source=\"altitude\"/><Metric label=\"Triangle area\" value=\"{area}\"/>",
  "program": "return {outline:[[10,90],[50,90-state.height],[90,90],[10,90]], altitude:[[50,90],[50,90-state.height]], area:40*state.height};"
}
```

For a dependency chain, give the reader a choice of starting point or outage and show the affected steps in order. Distinguish direct and indirect effects, stop at repeated nodes and identify uncertain links. A clear list of edges or a small impact table beats an unlabeled tangle of lines. Use observed or supplied data. Label hypothetical examples explicitly.
