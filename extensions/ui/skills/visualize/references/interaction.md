# Revisiting a decision

Expose only uncertainty the user actually has. Use short choices for a few alternatives, a slider for a bounded quantity and numeric entry for precision. Set the current value exactly. Do not invent factual limits. Explain illustrative ranges if needed.

Check eligibility before comparing prices. For savings, subtract the winning price from the next eligible price. Try an example with each possible winner and ensure the magnitude stays nonnegative. A signed difference needs its own direction, such as “rent minus buy”. Return the winner and the reason, a tie when equal, or the shortfall when nothing qualifies. Compute a single set of values for every label, chart and follow-up. Here the reader is comparing daily rental plans for one to twelve days.

```json
{
  "layout": "<Metric label=\"Better rate\" value=\"{best}\"/><Text>{reason}</Text><Slider id=\"days\" label=\"Rental days\" min=\"1\" max=\"12\" value=\"5\"/><Chart source=\"rates\" style=\"line\"/>",
  "program": "const rates=Array.from({length:12},(_,i)=>{const n=i+1;return {label:n+'d',series:'Daily',value:n*12,compare:{Membership:30+6*n},selected:n===state.days}}); const row=rates[state.days-1],a=row.value,b=row.compare.Membership; return {best:a===b?'Same price':a<b?'Daily':'Membership',rates,reason:a===b?'Both cost $'+a+'.':'$'+Math.min(a,b)+' total, saving $'+Math.abs(a-b)+'.'};"
}
```

At one day the daily rate is lower, at five days both cost 60, at six days membership saves 6. If the membership fee changes, recalculate the crossover as well as the default totals. Preserve other constraints, including the duration range. Give the new answer and the new reference together.

For a step-by-step exercise store only the progress that cannot be derived from the current inputs. Reopening can repeat initialization. Use a press for the next step. Do not store a second value for a slider in memory. The device already provides reset.

```json
{
  "layout": "<Metric label=\"Items remaining\" value=\"{left}\"/><LocalButton id=\"pack\" label=\"Pack one\" when=\"more\"/><Text when=\"done\">All packed</Text>",
  "program": "if(event.type==='press' && event.id==='pack') memory.packed=Math.min(4,(memory.packed||0)+1); const left=4-(memory.packed||0); return {left,more:left>0,done:left===0};"
}
```

Use a draft only if the reader benefits from continuing the conversation with their current selection. Include the selected facts in its text. It is editable and unsent. A local button cannot contact anyone, book anything or update a service.

For a requested checklist action, use `<CompleteTodo bot="exact-bot-id" item="2" revision="7"/>` only when a connected checklist tool just returned the existing open item, its owner and exact revision. Use the values from that result. This opens a review for the reader to confirm. It never completes the task by itself. When the tool or any identifier is missing, omit the action.
