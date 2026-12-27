#pragma once
#include <QObject>
#include <QPointer>
#include <QRect>
#include <QList>
class QMainWindow;
class QWidget;
class QTimer;
class QToolButton;
class SessionPane;

// Presentation only: shows the one session docked in a FullscreenWindow
// fullscreen, with a floating bar of window controls over it (except on macOS).
class SessionFullscreenController final : public QObject {
    Q_OBJECT
public:
    explicit SessionFullscreenController(QMainWindow* window);
    ~SessionFullscreenController() override;
    bool active() const { return active_; }
    SessionPane* target() const;
    void enter(SessionPane* pane, const QString& title);
    void exit();
    // Keeps fullscreen for the pane that replaced the target in its window (reconnect).
    void retarget(SessionPane* pane);
    // Sends only this window to the Dock; restoring it returns to fullscreen.
    void minimize();
    // Ends the session shown fullscreen.
    void closeSession();
    // macOS fullscreen windows have native close and exit controls in the
    // title bar that appears at the top edge, so they get no floating bar.
    static bool hasBar();
    bool pinned() const { return pinned_; }
    void setPinned(bool pinned);
    bool barRetracted() const { return active_ && !shown_; }
signals:
    void closeRequested(SessionPane* pane);
    // After exit; the pane is null when it was destroyed.
    void exited(SessionPane* pane);
protected:
    bool eventFilter(QObject* watched, QEvent* event) override;
private:
    void suppress(QWidget* widget);
    QWidget* surface() const;
    void buildBar(const QString& title);
    void focusTarget();
    // The bar floats over the session so the desktop reaches every screen
    // edge; unpinned, it slides above the top edge until the pointer returns.
    void place(bool shown, bool animate);
    void track();
    QMainWindow* window_;
    QPointer<SessionPane> pane_;
    QPointer<QWidget> focus_, bar_, row_;
    QList<QPointer<QWidget>> chrome_;
    Qt::WindowStates state_;
    QRect geometry_;
    quint64 generation_ = 0;
    bool active_ = false;
    bool shown_ = true;
    // Qt's window state does not follow AppKit moving a fullscreen window to
    // the Dock and back, so a timer watches the native window instead.
    void watchMinimize();
    bool minimizing_ = false, minimized_ = false;
    int minimizeChecks_ = 0;
    QTimer* minimizer_;
    // Shared by every window so the choice carries across fullscreen sessions.
    static inline bool pinned_ = false;
    QTimer* tracker_;
    QPointer<QToolButton> pin_;
    qint64 awaySince_ = -1;
    QMetaObject::Connection destroyed_;
};
