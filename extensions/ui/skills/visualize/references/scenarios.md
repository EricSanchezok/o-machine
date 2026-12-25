# Explore a decision with several moving parts

Start from a condition the reader can check. Separate hard limits from preferences. Eliminate options that cannot meet a hard limit before comparing the rest. If none work, explain the smallest relevant change or shortfall. Do not price an unavailable option at zero.

## Find the bottleneck

For a studio session, setting up lights and preparing props can run in parallel. Recording takes 20 minutes afterwards. The room is available for 60 minutes. Show what sets the finish time and how a change affects it. Keep both adjustable inputs close to the result. A short calculation is sufficient.

```json
{
  "layout": "<Heading>{finish}</Heading><Text>{constraint}</Text><Slider id=\"lights\" label=\"Lighting (minutes)\" min=\"5\" max=\"60\" step=\"5\" value=\"25\"/><Slider id=\"props\" label=\"Props (minutes)\" min=\"5\" max=\"60\" step=\"5\" value=\"35\"/><Section label=\"Total minutes by lighting time\"><Chart source=\"duration\" style=\"line\"/></Section>",
  "program": "const {lights,props}=state; const total=n=>Math.max(n,props)+20; const gap=60-total(lights); const finish=gap<0?(-gap)+' min over':gap===0?'Just on time':gap+' min spare'; const constraint=lights===props?'Both tasks finish together.':(lights>props?'Lighting':'Props')+' finishes last.'; const duration=[]; for(let n=5;n<=60;n+=5) duration.push({label:n+' min',x:n,series:'Total',value:total(n),compare:{Limit:60},selected:n===lights}); return {finish,constraint,duration};"
}
```

At 25 and 35 minutes the session takes 55 minutes. Speeding up lighting alone cannot help. At 40 and 35 there is no slack. At 45 and 35 the session runs 5 minutes over. A correction to the recording time changes every affected result, including the curve. Compute the rule once and use it for the entire answer.

## Revisit a decision

Suppose recording changes from 20 to 28 minutes while you are preparing the answer. Keep the original 25 and 35 minutes and the 60-minute room limit. The initial result becomes 63 minutes. Cutting three minutes from lighting still saves nothing. Cutting three from props now meets the limit exactly. Check the initial values, crossing, line and short reply together. If the reader then asks just for the overrun, answer “3 minutes” and drop the draft.

## Find a matching record

For an exact choice among records, a searchable, sorted table can be more useful than another plot. Keep each row small. Sort on a number and put the unit in the column header. Use the same fields throughout. The table displays up to 40 matches, with a count for remaining results.

```json
{
  "layout": "<TextInput id=\"search\" label=\"Find a class\"/><Table source=\"classes\" filter=\"search\" sort=\"Minutes\"/>",
  "data": {
    "classes": [
      {"Class":"Wheel throwing","Minutes":90},
      {"Class":"Glazing","Minutes":45},
      {"Class":"Hand building","Minutes":60}
    ]
  }
}
```

Use a short list of choices for a few fixed categories. When the dataset is large, filter or aggregate it first. Never include private columns just because the table hides them. If exact records are essential, give the reader a way to reach them.
