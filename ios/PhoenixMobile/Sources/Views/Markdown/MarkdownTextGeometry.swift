import UIKit

extension NSAttributedString.Key {
    /// A link in text drawn without a text view: a layout manager draws `.link` in its
    /// own color, and the text's color is the one to draw.
    static let markdownDrawnLink = NSAttributedString.Key("PhoenixMarkdownDrawnLink")
}

/// Where a laid-out text is drawn: its TextKit 1 stack and the origin of its text
/// container in a view. The one place that maps between points and characters, for a
/// text view and for a table's drawn cells alike.
@MainActor
struct MarkdownTextGeometry {
    let storage: NSTextStorage
    let layout: NSLayoutManager
    let container: NSTextContainer
    /// The container's origin, in the view's coordinates.
    let origin: CGPoint

    var length: Int { storage.length }

    private static let noSelection = NSRange(location: NSNotFound, length: 0)

    /// The rect of each line `range` covers, as a selection or a highlight is drawn.
    func lineRects(of range: NSRange) -> [CGRect] {
        let range = NSIntersectionRange(range, NSRange(location: 0, length: length))
        guard range.length > 0 else { return [] }
        let glyphs = layout.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
        var rects: [CGRect] = []
        layout.enumerateEnclosingRects(
            forGlyphRange: glyphs, withinSelectedGlyphRange: Self.noSelection, in: container
        ) { rect, _ in rects.append(rect.offsetBy(dx: origin.x, dy: origin.y)) }
        return rects
    }

    /// Where `range` is drawn, as one rect.
    func rect(of range: NSRange) -> CGRect {
        let whole = NSRange(location: 0, length: length)
        let glyphs = layout.glyphRange(
            forCharacterRange: NSIntersectionRange(range, whole), actualCharacterRange: nil)
        return layout.boundingRect(forGlyphRange: glyphs, in: container)
            .offsetBy(dx: origin.x, dy: origin.y)
    }

    /// The line a character is drawn on, and where the room made after it begins:
    /// on its right, up to the glyph drawn there, which is the next character in a
    /// left-to-right run and the one before it in a right-to-left one.
    func lineRect(
        ofCharacterAt index: Int, room: CGFloat, isRightToLeft: Bool
    ) -> (rect: CGRect, roomX: CGFloat)? {
        guard index < length else { return nil }
        let glyph = layout.glyphIndexForCharacter(at: index)
        guard glyph < layout.numberOfGlyphs else { return nil }
        var lineGlyphs = NSRange()
        let line = layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: &lineGlyphs)
        let used = layout.lineFragmentUsedRect(forGlyphAt: glyph, effectiveRange: nil)
        let glyphs = layout.glyphRange(
            forCharacterRange: storage.mutableString.rangeOfComposedCharacterSequence(at: index),
            actualCharacterRange: nil)
        let neighbor = isRightToLeft ? glyphs.location - 1 : NSMaxRange(glyphs)
        let edge = NSLocationInRange(neighbor, lineGlyphs)
            ? line.minX + layout.location(forGlyphAt: neighbor).x
            : used.maxX
        return (used.offsetBy(dx: origin.x, dy: origin.y), edge - room + origin.x)
    }

    /// The insertion point nearest `point`, between two composed characters.
    func index(nearest point: CGPoint) -> Int {
        guard length > 0 else { return 0 }
        var fraction: CGFloat = 0
        let character = layout.characterIndex(
            for: CGPoint(x: point.x - origin.x, y: point.y - origin.y), in: container,
            fractionOfDistanceBetweenInsertionPoints: &fraction)
        guard character < length else { return length }
        let composed = storage.mutableString.rangeOfComposedCharacterSequence(at: character)
        return fraction > 0.5 ? NSMaxRange(composed) : composed.location
    }

    /// `range`, widened to whole composed characters.
    func composed(_ range: NSRange) -> NSRange {
        // Clamped, not intersected: an empty range at the end is a place, which an
        // intersection would move to the start.
        let lower = min(max(range.location, 0), length)
        let upper = min(max(NSMaxRange(range), lower), length)
        let range = NSRange(location: lower, length: upper - lower)
        guard length > 0 else { return range }
        if range.length == 0 {
            guard range.location < length else { return range }
            let composed = storage.mutableString.rangeOfComposedCharacterSequence(at: range.location)
            return NSRange(location: composed.location, length: 0)
        }
        return storage.mutableString.rangeOfComposedCharacterSequences(for: range)
    }

    /// The character drawn under `point`, if any.
    func character(at point: CGPoint) -> Int? {
        guard length > 0 else { return nil }
        let local = CGPoint(x: point.x - origin.x, y: point.y - origin.y)
        let glyph = layout.glyphIndex(for: local, in: container)
        guard glyph < layout.numberOfGlyphs,
              layout.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: container)
                .insetBy(dx: -2, dy: -2).contains(local)
        else { return nil }
        return layout.characterIndexForGlyph(at: glyph)
    }

    /// The link drawn under `point`.
    func link(at point: CGPoint) -> URL? {
        guard let index = character(at: point) else { return nil }
        return (storage.attribute(.link, at: index, effectiveRange: nil)
            ?? storage.attribute(.markdownDrawnLink, at: index, effectiveRange: nil)) as? URL
    }

    /// The lines of the link drawn at a point.
    func linkRects(at point: CGPoint) -> [CGRect] {
        guard let index = character(at: point) else { return [] }
        let whole = NSRange(location: 0, length: storage.length)
        for key in [NSAttributedString.Key.link, .markdownDrawnLink] {
            var range = NSRange()
            if storage.attribute(key, at: index, longestEffectiveRange: &range, in: whole) != nil {
                return lineRects(of: range)
            }
        }
        return []
    }

    /// Whether the character at `index` is laid out right to left: its own direction,
    /// or for a neutral one such as a space, the last strong one before it, or the text's.
    private func isRightToLeft(_ index: Int) -> Bool {
        let string = storage.mutableString
        var at = index
        while at >= 0 {
            let character = string.substring(with: string.rangeOfComposedCharacterSequence(at: at))
            switch MarkdownTextCache.writingDirection(character) {
            case .rightToLeft: return true
            case .leftToRight: return false
            default: at = string.rangeOfComposedCharacterSequence(at: at).location - 1
            }
        }
        return MarkdownTextCache.writingDirection(storage.string) == .rightToLeft
    }

    /// Whether the text's paragraph runs right to left: its first strong character's
    /// direction, as natural alignment decides.
    var isBaseRightToLeft: Bool { MarkdownTextCache.writingDirection(storage.string) == .rightToLeft }

    /// An insertion point's caret, at the edge of the character it comes before, on the
    /// side that character's direction leads with; at a line's end, after the last one.
    func caret(at index: Int) -> CGRect {
        guard length > 0 else {
            let height = layout.extraLineFragmentRect.height
            return CGRect(x: origin.x, y: origin.y, width: 2, height: height > 0 ? height : 17)
        }
        let index = min(max(index, 0), length)
        let string = storage.mutableString
        var lineGlyphs = NSRange()
        let line = layout.lineFragmentRect(
            forGlyphAt: layout.glyphIndexForCharacter(at: min(index, length - 1)), effectiveRange: &lineGlyphs)
        let lineCharacters = layout.characterRange(forGlyphRange: lineGlyphs, actualGlyphRange: nil)
        let x: CGFloat
        if index < length, index < NSMaxRange(lineCharacters) {
            let character = rect(of: string.rangeOfComposedCharacterSequence(at: index))
            x = isRightToLeft(index) ? character.maxX : character.minX
        } else {
            let before = string.rangeOfComposedCharacterSequence(at: index - 1)
            let character = rect(of: before)
            x = isRightToLeft(before.location) ? character.minX : character.maxX
        }
        return CGRect(x: x, y: origin.y + line.minY, width: 2, height: line.height)
    }

    /// Draws the text and its inline code boxes in the current context.
    func draw() {
        let glyphs = layout.glyphRange(for: container)
        layout.drawBackground(forGlyphRange: glyphs, at: origin)
        layout.drawGlyphs(forGlyphRange: glyphs, at: origin)
    }
}

/// How annotated passages and their numbers are drawn (REQ-IOS-025), wherever the text is.
@MainActor
enum MarkdownDecoration {
    static let emphasis = UIColor.systemBlue.withAlphaComponent(0.35)
    private static let badgeFill = UIColor(red: 220 / 255, green: 167 / 255, blue: 43 / 255, alpha: 0.45)

    /// The highlight behind each of `ranges`.
    static func path(_ ranges: [NSRange], in geometry: MarkdownTextGeometry) -> UIBezierPath? {
        guard !ranges.isEmpty else { return nil }
        let path = UIBezierPath()
        for range in ranges {
            for rect in geometry.lineRects(of: range) {
                path.append(UIBezierPath(roundedRect: rect, cornerRadius: 2))
            }
        }
        return path
    }

    /// The highlights of a text, set apart where `emphasized`.
    static func highlights(
        _ highlighted: [NSRange], emphasized: [NSRange], in geometry: MarkdownTextGeometry
    ) -> (plain: UIBezierPath?, emphasized: UIBezierPath?) {
        (path(highlighted.filter { !emphasized.contains($0) }, in: geometry), path(emphasized, in: geometry))
    }

    /// Where a badge is drawn: in the room made for it after its character.
    static func frame(of badge: MarkdownAnnotationBadge, in geometry: MarkdownTextGeometry) -> CGRect? {
        guard let line = geometry.lineRect(
            ofCharacterAt: badge.end, room: badge.width, isRightToLeft: badge.isRightToLeft)
        else { return nil }
        let size = badge.size
        return CGRect(
            origin: CGPoint(x: line.roomX + MarkdownAnnotationBadge.spacing, y: line.rect.midY - size.height / 2),
            size: size)
    }

    /// The labels that draw the badges in `host`, made as needed and kept.
    static func layoutBadges(
        _ badges: [(badge: MarkdownAnnotationBadge, geometry: MarkdownTextGeometry)],
        emphasized: Set<Int>, labels: inout [UILabel], in host: UIView
    ) {
        while labels.count < badges.count {
            let label = UILabel()
            label.textAlignment = .center
            label.layer.cornerRadius = 4
            label.layer.masksToBounds = true
            label.isAccessibilityElement = false
            host.addSubview(label)
            labels.append(label)
        }
        for (index, label) in labels.enumerated() {
            guard index < badges.count,
                  let frame = frame(of: badges[index].badge, in: badges[index].geometry)
            else {
                label.isHidden = true
                continue
            }
            let badge = badges[index].badge
            let isEmphasized = !emphasized.isDisjoint(with: badge.numbers)
            label.isHidden = false
            label.font = MarkdownAnnotationBadge.font
            label.text = badge.label
            label.backgroundColor = isEmphasized ? .systemBlue : badgeFill
            label.textColor = isEmphasized ? .white : .label
            label.frame = frame
        }
    }

    /// Brings `rect` of `view` into view: across any wide block it is drawn in, such as a
    /// code block or a table, and to the middle of the outermost scroll view, the transcript.
    static func reveal(_ rect: CGRect, of view: UIView) {
        var scrolls: [UIScrollView] = []
        var ancestor = view.superview
        while let current = ancestor {
            if let scroll = current as? UIScrollView { scrolls.append(scroll) }
            ancestor = current.superview
        }
        func isWide(_ scroll: UIScrollView) -> Bool { scroll.contentSize.width > scroll.bounds.width + 0.5 }
        for wide in scrolls where isWide(wide) {
            wide.scrollRectToVisible(view.convert(rect, to: wide).insetBy(dx: -12, dy: 0), animated: false)
        }
        guard let scroll = scrolls.last(where: { !isWide($0) }) else { return }
        let passage = view.convert(rect, to: scroll)
        let top = -scroll.adjustedContentInset.top
        let bottom = max(top, scroll.contentSize.height + scroll.adjustedContentInset.bottom - scroll.bounds.height)
        let y = min(max(passage.midY - scroll.bounds.height / 2, top), bottom)
        scroll.setContentOffset(CGPoint(x: scroll.contentOffset.x, y: y), animated: true)
    }
}
