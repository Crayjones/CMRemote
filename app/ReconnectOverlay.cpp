#include "ReconnectOverlay.h"
#include <QEvent>
#include <QLabel>
#include <QPainter>
#include <QPushButton>
#include <QRegularExpression>
#include <QVBoxLayout>

ReconnectOverlay::ReconnectOverlay(QWidget* session) : QWidget(session) {
    setObjectName("reconnectOverlay"); setCursor(Qt::ArrowCursor);
    // Takes the keyboard without focusing the button: a key typed as the
    // connection drops must not press it.
    setFocusPolicy(Qt::StrongFocus);
    auto* layout = new QVBoxLayout(this); layout->setContentsMargins(40, 40, 40, 40); layout->setSpacing(0);
    auto* title = new QLabel("Disconnected", this); title->setObjectName("reconnectTitle");
    title->setStyleSheet("color: white; background: transparent; font-size: 22px; font-weight: 600;");
    reason_ = new QLabel(this); reason_->setObjectName("reconnectReason"); reason_->setTextFormat(Qt::PlainText);
    reason_->setWordWrap(true); reason_->setStyleSheet("color: #e4e4e4; background: transparent;");
    auto* button = new QPushButton("Reconnect", this); button->setObjectName("reconnectButton"); button->setMinimumSize(150, 36);
    // Equal stretch above and below keeps the button in the middle of the screen.
    auto* above = new QVBoxLayout; above->setSpacing(6); above->setContentsMargins(0, 0, 0, 14); above->addStretch(1);
    for (auto* label : {title, reason_}) { label->setAlignment(Qt::AlignCenter); above->addWidget(label); }
    layout->addLayout(above, 1); layout->addWidget(button, 0, Qt::AlignCenter); layout->addStretch(1);
    connect(button, &QPushButton::clicked, this, &ReconnectOverlay::reconnectRequested);
    session->installEventFilter(this); setGeometry(session->rect());
}
void ReconnectOverlay::setReason(QString reason) {
    // The status line's advice is for tabs; here the button gives it.
    static const QRegularExpression advice("[\\s;.\u2014]*use Reconnect or close this tab\\.?\\s*$", QRegularExpression::CaseInsensitiveOption);
    reason = reason.remove(advice).trimmed();
    reason_->setText(reason); reason_->setVisible(!reason.isEmpty() && reason != "Disconnected");
}
// Dark enough that white text reads over a white desktop.
void ReconnectOverlay::paintEvent(QPaintEvent*) { QPainter(this).fillRect(rect(), QColor(12, 12, 12, 228)); }
bool ReconnectOverlay::eventFilter(QObject* watched, QEvent* event) {
    if (watched == parent() && event->type() == QEvent::Resize) setGeometry(parentWidget()->rect());
    return QWidget::eventFilter(watched, event);
}
