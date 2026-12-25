# Comparisons and trends

Start with the question that separates the options. To judge a gap use bars from zero. For a trend use a line in time order. Keep values numeric and put a shared unit in the heading. Describe what changed in the reply. A short series can stand alone without inputs or a program.

Plot recorded values at their actual sampling times. For measured series, report the first observation with a lead. Do not insert an estimated tie or assign a time between samples unless the reader asks for an estimate. An increasing signed difference can still mean a widening gap after a reversal. Compare absolute distances before saying the gap shrank. A price formula is different. You can solve it for a break-even input, then check whether the input is allowed.

```json
{
  "layout": "<Heading>Minutes per trip</Heading><Chart source=\"trips\"/>",
  "data": {
    "trips": [
      {
        "label": "Walk",
        "value": 32
      },
      {
        "label": "Bus",
        "value": 21
      },
      {
        "label": "Bike",
        "value": 14
      }
    ]
  }
}
```

For two or three aligned series use one record per observation. Give the primary value a name and put one or two other named values in `compare`. For three prices at the same attendance, one observation might be `{"label":"6 people","value":120,"series":"Garden","compare":{"Loft":150,"Hall":138}}`. Keep the same names on every observation. Never join the last point of one line to the start of the next. Older readers may show only the primary series, so state the essential comparison in the reply. For more series, offer a choice of comparison or a table. Never connect unknown observations as zeros. Use a table or separate runs when gaps matter.

```json
{
  "layout": "<Heading>Weekly orders</Heading><Chart style=\"line\" source=\"orders\"/>",
  "data": {
    "orders": [
      {
        "label": "W1",
        "value": 21,
        "series": "Orders",
        "compare": {
          "Target": 24
        }
      },
      {
        "label": "W2",
        "value": 26,
        "series": "Orders",
        "compare": {
          "Target": 25
        }
      },
      {
        "label": "W3",
        "value": 29,
        "series": "Orders",
        "compare": {
          "Target": 27
        }
      },
      {
        "label": "W4",
        "value": 25,
        "series": "Orders",
        "compare": {
          "Target": 28
        }
      }
    ]
  }
}
```

Compare aligned observations row by row. For a claim about the first lead, check who led in the preceding period, including ties. In this example orders are one short of target in W2, two ahead in W3 and three short in W4. W3 is the first lead and it does not last. Check all series even when the question names one of them. For a change in rank, separate who improved most from who finished first.

When raw counts are misleading, compare rates computed with the same denominator definition. Keep sample sizes available. For a combined rate sum numerators and denominators separately. Do not average percentages from different-sized groups. Use comparable windows, distinguish percentage points from relative change, and separate observed changes from claims about their cause.

Lines use equal spacing by default. For unequal intervals, add a numeric `x` to each observation in strictly increasing order. Keep a short readable label. For a line controlled by an input, include the current value among the samples and set `selected` to true on that point only. Do not put a cursor on a different sample. For a comparison at the current setting alone use bars and recalculate their values.

Prefer a short table for exact lookup. Keep the first view to two or three short columns. Use a choice to reveal another measure if needed. Avoid a wide table of every possible input combination when the reader can freely change those inputs. Use consistent, localized keys and actual numbers for numeric sorting. Show a search field only when readers need to find individual records. For a long table, explain the subset or provide filtering instead of silently discarding rows.
