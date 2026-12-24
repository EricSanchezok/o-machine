# Make the mechanism legible

Start with what the reader cannot see in prose. Choose a side, plan or section view. Keep fixed objects still. Put the cause and its effect in one frame, then vary just the cause. A few recognizable shapes, an arrow and one measurement can carry the explanation.

## Before composing

1. Sketch the bounds mentally on a 320 by 190 canvas. Leave 16 units around strokes and more around text. For a centered caption allow half its width on either side. Estimate 7 units per Latin letter or 14 per CJK character. Use short names. Keep large values and long sentences outside the drawing.
2. Paint background guides first, then the objects, then arrows and text. Use muted dashed guides for a reference, a solid accent for the active object and a second color only for contrast. Use the same color for the same quantity. Convey the distinction through position, shape or words too.
3. Build a moving object around its own origin in a group. Rotate or move the group. Keep its measurements upright. Positive rotation runs clockwise. For a force include an arrowhead at the destination. For a distance use a dimension between the endpoints. Leave clear space for the caption.
4. Derive the geometry and the displayed value from the same variable. Check minimum, initial and maximum positions. Watch for a disappearing object, colliding captions, a flipped arrow and impossible geometry. Explain any deliberate simplification. Do not invent precision.

## Link one change to an observable result

A winding drum has a fixed center and a moving mark. The free end moves as the drum turns. The diameter determines the real length. The illustration compresses the horizontal scale so it stays readable.

```json
{
  "layout": "<Heading>One turn unwinds one circumference</Heading><Drawing label=\"Cable leaves the top of a drum as it rotates clockwise\" source=\"reel\"/><Slider id=\"angle\" label=\"Rotation (°)\" min=\"0\" max=\"360\" step=\"15\" value=\"90\"/><Details label=\"How the length is calculated\"><Text>Multiply the circumference of a drum with a 10 cm radius by the fraction of a turn. The cable is shown at reduced scale.</Text></Details>",
  "program": "const a=state.angle, length=20*Math.PI*a/360, end=154+128*a/360; return {reel:{width:320,height:182,shapes:[{type:'circle',cx:80,cy:93,r:49,color:'teal',fill:'teal',opacity:0.14},{type:'circle',cx:80,cy:93,r:49,color:'teal',strokeWidth:3},{type:'group',translate:[80,93],rotate:a,label:'Drum',note:'The mark follows a point on the rim.',shapes:[{type:'line',from:[0,0],to:[0,-47],color:'teal'},{type:'circle',cx:0,cy:-40,r:4,fill:'teal',color:'none'}]},{type:'circle',cx:80,cy:93,r:5,fill:'ink'},{type:'arc',cx:80,cy:93,r:64,start:45,end:140,arrow:true,color:'muted'},{type:'line',from:[80,44],to:[end,44],color:'orange',strokeWidth:3},{type:'rect',x:end-3,y:36,width:7,height:16,radius:2,fill:'orange',color:'none'},{type:'line',from:[154,61],to:[154,116],dashed:true,color:'muted',strokeWidth:1},{type:'text',x:220,y:97,text:length.toFixed(1)+' cm',size:19},{type:'text',x:220,y:118,text:'Unwound',color:'muted'}]}};"
}
```

At a quarter turn the free length is 15.7 cm. At a full turn the mark returns to its initial orientation while the length reaches 62.8 cm. Both observations matter. The supported operations appear in the component catalog.

## Let the reader inspect parts

A visible caption is a text shape. A label identifies a tappable part. Use a group so its whole silhouette responds. Give a part a note only if it adds a useful fact. For a choice that changes the answer, match the part labels to control options exactly and link the drawing with select. Keep the control available for keyboard and screen reader users. No program is needed here.

```json
{
  "layout": "<Drawing source=\"routes\" select=\"path\" label=\"Two paths from source to outlet\"/><Tabs id=\"path\" label=\"Route\" options=\"Upper|Lower\" value=\"Upper\"/><Text when=\"path\" equals=\"Upper\">The upper route passes through the filter.</Text><Text when=\"path\" equals=\"Lower\">The lower route bypasses the filter.</Text>",
  "data": {
    "routes": {
      "width": 320,
      "height": 162,
      "shapes": [
        {
          "type": "group",
          "label": "Upper",
          "shapes": [
            {
              "type": "curve",
              "points": [
                [
                  28,
                  81
                ],
                [
                  80,
                  14
                ],
                [
                  238,
                  14
                ],
                [
                  292,
                  81
                ]
              ],
              "color": "teal",
              "strokeWidth": 4
            },
            {
              "type": "rect",
              "x": 141,
              "y": 19,
              "width": 38,
              "height": 24,
              "radius": 5,
              "color": "teal",
              "fill": "paper"
            },
            {
              "type": "text",
              "x": 160,
              "y": 64,
              "text": "Filter"
            }
          ]
        },
        {
          "type": "group",
          "label": "Lower",
          "shapes": [
            {
              "type": "curve",
              "points": [
                [
                  28,
                  81
                ],
                [
                  80,
                  148
                ],
                [
                  238,
                  148
                ],
                [
                  292,
                  81
                ]
              ],
              "color": "orange",
              "strokeWidth": 4,
              "dashed": true
            },
            {
              "type": "text",
              "x": 160,
              "y": 116,
              "text": "Bypass"
            }
          ]
        },
        {
          "type": "circle",
          "cx": 28,
          "cy": 81,
          "r": 7,
          "fill": "ink"
        },
        {
          "type": "circle",
          "cx": 292,
          "cy": 81,
          "r": 7,
          "fill": "ink"
        }
      ]
    }
  }
}
```

For a fixed explanation omit controls. For a small quantity comparison use a chart. Avoid hand-drawing axes, buttons, title bars or complex text in a scene.
