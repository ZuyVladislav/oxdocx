#let dc-review-anchor(n) = box(width: 0pt, height: 0pt)[#metadata(n) <dc-review-anchor>]

#let dc-review-entry(entry, fs) = {
  let body-fill = if entry.resolved { rgb("#BFBFBF") } else { black }
  set text(dir: if entry.rtl { rtl } else { ltr })
  set align(if entry.rtl { right } else { left })
  if entry.kind == "format" {
    text(size: fs, fill: entry.color, weight: "bold")[Formatted: ]
    text(size: fs, fill: body-fill, entry.body)
  } else {
    let tag = if entry.initial != "" { entry.initial } else { entry.author }
    let ntag = [#tag#entry.number]
    text(font: dc-review-label-font, size: fs, fill: body-fill, weight: "bold")[Commented [#ntag]:]
    if entry.resolved {
      [#h(3pt)#text(size: fs * 0.82, fill: rgb("#64748B"), "[Resolved]")]
    }
    if entry.body != "" {
      [#h(2.5pt)]
      text(size: fs, fill: body-fill, entry.body)
    }
  }
}

// Padding, border and corner radius stay fixed on paper. Text advances
// use the document coordinate system and scale with the body.
#let dc-review-card(card, width, fs, k) = block(
  width: width,
  inset: (x: 3.4pt / k, top: 2.67pt / k, bottom: 1.64pt / k),
  radius: 2.4pt / k,
  stroke: (0.36pt / k) + (if card.resolved { card.border } else { card.color }),
  fill: card.fill,
  clip: true,
  above: 0pt,
  below: 0pt,
)[
  #set text(size: fs, top-edge: 0.95em, bottom-edge: 0.286em)
  #set par(justify: false, leading: 0pt, spacing: 2pt)
  #dc-review-entry(card, fs)
]

#let dc-review-margin(paper, height, body-right, extension, k) = {
  let pane-left = body-right + 9.15pt
  let pane-width = calc.min(257.3pt, paper + extension - pane-left)
  let all-marks = query(<dc-review-anchor>).filter(mark => {
    let id = mark.value
    id >= 1 and id <= dc-review-cards.len()
  })
  if all-marks.len() == 0 {
    metadata(("dc-margin-pane", paper.pt(), height.pt(), 0.0))
  } else {
    metadata(("dc-margin-pane", paper.pt(), height.pt(), extension.pt()))
    if pane-width > 0pt {
      place(top + left, dx: pane-left, rect(
        width: pane-width, height: height, fill: rgb("#F2F2F2"), stroke: none,
      ))
    }
  }
  let number = here().page()
  let marks = all-marks.filter(mark => mark.location().page() == number)
  if marks.len() > 0 {
    let marks = marks.sorted(key: mark => (mark.location().position().y, mark.location().position().x))
    let side = pane-left + 16.67pt / k
    let card-width = calc.max(1pt, pane-left + pane-width - side - 3.4pt / k)
    let top-edge = 10pt
    let bottom-edge = height - 10pt
    let avail-h = bottom-edge - top-edge

    let unique-marks = ()
    let seen = ()
    for mark in marks {
      let id = mark.value
      if id in seen { continue }
      seen.push(id)
      let count = dc-review-cards.at(id - 1).thread-len
      let point = mark.location().position()
      for number in range(id, id + count) {
        unique-marks.push((id: number, point: point))
      }
    }

    let gap = 0.72pt / k
    let chosen-cards = ()
    let chosen-overflow = ()
    for fs in (dc-review-size, 7.5pt, 6.5pt, 5.5pt) {
      if fs > dc-review-size { continue }
      let trial = ()
      let trial-overflow = ()
      let total = 0pt
      for m in unique-marks {
        let card = dc-review-cards.at(m.id - 1)
        let bx = dc-review-card(card, card-width, fs, k)
        let h = measure(bx).height
        let needed = if trial.len() == 0 { h } else { total + gap + h }
        if needed <= avail-h {
          trial.push((box: bx, card: card, point: m.point, height: h))
          total = needed
        } else {
          trial-overflow.push(m.id)
        }
      }
      chosen-cards = trial
      chosen-overflow = trial-overflow
      if trial-overflow.len() == 0 { break }
    }

    let n = chosen-cards.len()
    let ys = ()
    let cursor = top-edge
    for item in chosen-cards {
      let anchor-y = calc.max(top-edge, calc.min(bottom-edge, item.point.y - 2pt))
      let target-off = calc.min(7.5pt, item.height * 0.5)
      let ideal-y = anchor-y - target-off
      let y = calc.max(cursor, ideal-y)
      ys.push(y)
      cursor = y + item.height + gap
    }
    if n > 0 {
      let last-bottom = ys.at(n - 1) + chosen-cards.at(n - 1).height
      if last-bottom > bottom-edge {
        let rev = ()
        let limit = bottom-edge
        for offset in range(n) {
          let idx = n - 1 - offset
          let h = chosen-cards.at(idx).height
          let y = calc.min(ys.at(idx), limit - h)
          let y = calc.max(top-edge, y)
          rev.push(y)
          limit = y - gap
        }
        ys = rev.rev()
      }
    }

    let elbow = pane-left - 3.5pt / k
    for (idx, item) in chosen-cards.enumerate() {
      let y = ys.at(idx)
      let ink = if item.card.resolved { item.card.border } else { item.card.color }
      let dotted = (paint: ink, thickness: 0.18pt / k, dash: (0.54pt / k, 0.54pt / k))
      let x = calc.min(item.point.x, elbow)
      let foot = item.point.y + 2pt
      if x < elbow {
        place(top + left, line(start: (x, foot), end: (elbow, foot), stroke: dotted))
      }
      place(top + left, line(start: (elbow, foot), end: (side, y + 4.6pt / k), stroke: dotted))
      place(top + left, dx: side, dy: y, item.box)
    }
    if chosen-overflow.len() > 0 { [#metadata(chosen-overflow) <dc-review-overflow>] }
  }
}

#let dc-review-overflow() = {
  let entries = query(<dc-review-overflow>).map(item => item.value).flatten().dedup().sorted()
  if entries.len() > 0 {
    pagebreak(weak: true)
    set text(font: ("Segoe UI", "Liberation Sans", "DejaVu Sans", "Arial"), size: 8.5pt)
    set par(justify: false, spacing: 5pt)
    text(size: 13pt, weight: "bold", "Comments")
    parbreak()
    for number in entries {
      let card = dc-review-cards.at(number - 1)
      dc-review-entry(card, 8.5pt)
      parbreak()
      v(7pt)
    }
  }
}
