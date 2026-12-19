import SwiftUI
import TcrBarCore

/// `.panel` — the panel itself: 372 pt wide, radius 18, padding 10 10 8, a 1 pt
/// `line` border with a brighter top edge, and tabular figures throughout.
///
/// This is the shell every tab draws inside. It owns the chrome and nothing else:
/// the header, the segmented control, the summary block, and the footer's rule.
///
/// The tabs come straight after the header, ABOVE the summary (2026-10-16). Each
/// tab answers a different question in the summary block, so its height differs
/// per tab: one line on Accounts and Peers, two on Sessions, three on Tools, and
/// the Tools line wraps by its own numbers. Drawn above the tabs, that block moved
/// the whole strip by up to 33 pt on every tab switch and on some polls. Under the
/// tabs it moves only what is below it.
/// What goes between the strip and the footer is the tab's own business, which is
/// why `content` is a closure rather than a switch in here — the Accounts tab is
/// transcribed from the mockup under `PanelV4/`, while Sessions and Tools keep
/// the views they already had (Gil, 2026-09-13: "i think just accounts need
/// fixing … the others i think ours look better").
///
/// The corner, the border and the top edge are the shared-chrome fix. Measured
/// against the approved mockup: its corner rounds over 18 pt, row y=0 is the
/// `rgba(255,255,255,.18)` top edge and a 1 pt `line` border runs the perimeter,
/// while every earlier round of this panel had pixel (0,0) already at panel fill
/// — radius 0, no border, no top edge. It is the single largest block of wrong
/// pixels on all three tabs, and it is drawn once, here, for all of them.
struct PanelV4<Summary: View, Content: View, Footer: View>: View {
    var title: String = "tcr fleet"
    /// "updated 4s ago", or `nil` before the first poll lands.
    let freshness: String?
    let tabs: [PanelTab]
    let selected: PanelTab
    let badges: [PanelTab: Int]
    let onSelect: (PanelTab) -> Void
    let onSettings: () -> Void
    /// Draw the panel's own rounded border and clip. Off in the live popover, whose
    /// frame already has its own (smaller) radius: both drew, and a crescent of the
    /// popover's material showed between the two corners.
    var drawsOwnFrame = true
    /// How many account rows this panel is about to draw, or `nil` on a
    /// not-a-fleet state. Recorded — not drawn — so the density tokens can
    /// resolve `PanelDensity.auto` (Gil, 2026-09-13: "make compact the default
    /// please above 4 accounts").
    var accountCount: Int?
    /// Each tab's summary block, body and footer. Called for EVERY tab in
    /// `tabs`, not only the selected one: see ``tabLayers``.
    @ViewBuilder var summary: (PanelTab) -> Summary
    @ViewBuilder var content: (PanelTab) -> Content
    @ViewBuilder var footer: (PanelTab) -> Footer

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// The tab the panel's height is easing away from, and the one it last
    /// settled on. See ``SelectedTabLayout`` for how the ease is driven.
    @State private var resizeFrom: PanelTab?
    @State private var lastTab: PanelTab?
    /// Bumped by one per switch; `resizePhase` animates up to it.
    @State private var resizeTarget: CGFloat = 0
    @State private var resizePhase: CGFloat = 0

    var body: some View {
        // Before any `V4` token in the tree below is read. A `static var`
        // density token is evaluated during layout by views with no fleet in
        // scope, so the count has to be current by the time the first of them
        // runs — which is why it is set here, in the shell, and not inside the
        // Accounts tab three levels down.
        PanelDensityPreference.setAccountCount(accountCount)
        return panelBody
    }

    private var panelBody: some View {
        VStack(alignment: .leading, spacing: 0) {
            PanelHeader(title: title, freshness: freshness, onSettings: onSettings)
            SegmentedTabs(
                tabs: tabs, selected: selected, badges: badges, onSelect: onSelect)
            tabLayers
        }
        .padding(.top, V4.panelPaddingTop)
        .padding(.horizontal, V4.panelPaddingSide)
        .padding(.bottom, V4.panelPaddingBottom)
        .frame(width: V4.panelWidth)
        .background(Tok.panel)
        .modifier(OwnFrame(on: drawsOwnFrame))
    }

    /// Every tab, one over the other, at the tallest one's height, with only
    /// the selected one visible (Gil, 2026-10-16: "can you make also it to not
    /// change the height?").
    ///
    /// The panel is the selected tab's own height (``SelectedTabLayout``), so a
    /// switch resizes the popover, eased by ``SelectedTabLayout``. #514 had pinned it
    /// at the tallest tab's, which left a short tab under a long empty band
    /// that never went away. Not the cap: each tab's list is still
    /// clamped to the budget (`PanelHeight.listBudget`) and no further, so a
    /// two-account fleet stays a short panel (review finding 11).
    ///
    /// Why every tab is drawn rather than each one's height computed: what
    /// makes a tab tall is its summary lines, its list and its footer, and two
    /// of those wrap by their own text. Only a layout pass knows them, and a
    /// tab nobody draws gets no layout pass.
    ///
    /// The hidden tabs are drawn at zero opacity, take no clicks, leave the
    /// accessibility tree and are disabled, so neither the pointer, VoiceOver
    /// nor the Tab key can reach them. Their identity never changes with the
    /// selection, so a switch fires no `onAppear`: anything a tab does when it
    /// is looked at (the Peers tab's read, the Accounts tab's lent-to read)
    /// keys on `selected` instead.
    ///
    /// The footer sits at the bottom of the shared height on every tab, after
    /// a spacer, so Quit stays where it is too.
    ///
    /// The Sessions and Tools lists take the spacer's room ahead of it when
    /// they have rows to fill it with (`View.tabListFrame`), at a layout
    /// priority above their siblings'. A stack hands a higher-priority child
    /// everything down to its siblings' MINIMUM heights, so on those two tabs
    /// the summary and the footer are held at their own heights: without that
    /// the list took up to two points from the footer and moved its rows
    /// (measured in the `28-live-list` renders). Only those two: holding the
    /// Accounts tab's summary and footer too changed how its own list shares
    /// the room a taller tab leaves, and moved its group boxes by two points
    /// (scenes 15 and 19).
    private var tabLayers: some View {
        SelectedTabLayout(
            selected: tabs.firstIndex(of: selected),
            from: resizeFrom.flatMap { tabs.firstIndex(of: $0) },
            phase: resizePhase, target: resizeTarget
        ) {
            ForEach(tabs, id: \.self) { tab in
                let shown = tab == selected
                VStack(alignment: .leading, spacing: 0) {
                    heldWhereAListFills(summary(tab), on: tab)
                    content(tab)
                    Spacer(minLength: 0)
                    heldWhereAListFills(footer(tab), on: tab)
                }
                .opacity(shown ? 1 : 0)
                .allowsHitTesting(shown)
                .accessibilityHidden(!shown)
                .disabled(!shown)
            }
        }
        .onAppear { lastTab = selected }
        .onChange(of: selected) { tab in
            // shortcut: a switch mid-ease starts from the last tab's full
            // height, not the height on screen; fine for a 0.22 s ease.
            resizeFrom = lastTab
            lastTab = tab
            resizeTarget += 1
            // Only the height animates, and with no spring: the tab's content
            // swaps at once and the panel's edge expands or collapses to it.
            if reduceMotion {
                resizePhase = resizeTarget
            } else {
                withAnimation(.easeInOut(duration: 0.22)) { resizePhase = resizeTarget }
            }
        }
    }

    /// `part` at its own height on a tab whose list fills the room above the
    /// footer (`PanelTab.listFillsPanel`), and untouched on every other tab.
    @ViewBuilder
    private func heldWhereAListFills<Part: View>(_ part: Part, on tab: PanelTab) -> some View {
        if tab.listFillsPanel {
            part.fixedSize(horizontal: false, vertical: true)
        } else {
            part
        }
    }
}

extension PanelTab {
    /// The tabs whose list takes the room a taller tab leaves, down to the
    /// footer (`View.tabListFrame`).
    var listFillsPanel: Bool {
        switch self {
        case .sessions, .tools: return true
        case .accounts, .peers, .disk: return false
        }
    }
}

/// Lays every child at the same origin and the same size: the width it is
/// offered and the SELECTED child's own height, so the panel fits the tab on
/// screen and shrinks back when you leave a tall one (owner, 2026-12-17; this
/// reverses #514's tallest-tab height). `selected` is `nil` only if the
/// selection is not among the tabs, and then the tallest child wins.
///
/// Every tab is still laid out under the selected one (see ``tabLayers``), so
/// a switch fires no `onAppear`; only the height follows the selection.
///
/// A switch eases the height from the `from` tab's to the selected one's. The
/// ease lives in LAYOUT, as `phase` (the animatable value) closing on
/// `target`, because the popover takes its size from layout: a SwiftUI
/// render-only animation would ease the content while the popover's frame
/// jumped, which read as a bounce.
struct SelectedTabLayout: Layout {
    let selected: Int?
    var from: Int? = nil
    var phase: CGFloat = 0
    var target: CGFloat = 0

    var animatableData: CGFloat {
        get { phase }
        set { phase = newValue }
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        PanelDrawCount.layout()
        let ideal = ProposedViewSize(width: proposal.width, height: nil)
        let heights = subviews.map { $0.sizeThatFits(ideal).height }
        let width = proposal.width ?? subviews.map { $0.sizeThatFits(ideal).width }.max() ?? 0
        return CGSize(
            width: width,
            height: PanelHeight.tabHeight(
                heights, selected: selected, from: from, progress: 1 - (target - phase)))
    }

    func placeSubviews(
        in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
    ) {
        for subview in subviews {
            subview.place(
                at: bounds.origin, anchor: .topLeading,
                proposal: ProposedViewSize(width: bounds.width, height: bounds.height))
        }
    }
}

/// The panel's rounded edge, for when nothing else frames it (the render harness).
private struct OwnFrame: ViewModifier {
    let on: Bool

    @ViewBuilder func body(content: Content) -> some View {
        if on { framed(content) } else { content }
    }

    private func framed(_ content: Content) -> some View {
        content
            .overlay(
                RoundedRectangle(cornerRadius: V4.panelRadius, style: .continuous)
                    .strokeBorder(Tok.cardLine, lineWidth: V4.panelBorderWidth)
            )
            .overlay(alignment: .top) {
                // `border-top-color:rgba(255,255,255,.18)` — the lit edge that makes
                // the panel read as a raised surface rather than a painted rectangle.
                // Drawn as a clipped top segment rather than a second full border, so
                // the sides keep the `line` colour the sheet gives them.
                RoundedRectangle(cornerRadius: V4.panelRadius, style: .continuous)
                    .strokeBorder(
                        Tok.panelTopEdge.opacity(V4.panelTopEdgeAlpha), lineWidth: V4.panelBorderWidth
                    )
                    .mask(
                        LinearGradient(
                            colors: [.black, .clear],
                            startPoint: .top, endPoint: .bottom)
                    )
                    .allowsHitTesting(false)
            }
            .clipShape(RoundedRectangle(cornerRadius: V4.panelRadius, style: .continuous))
    }
}
