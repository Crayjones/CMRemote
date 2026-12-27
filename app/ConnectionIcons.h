#pragma once
#include <QIcon>
#include <QJsonObject>
#include <QStringList>
#include <QVariant>

namespace ConnectionIcons {
const QStringList& names();
QIcon resolve(const QString& name, bool folder = false);
QIcon profile(const QJsonObject& profile);
// A connection file at the top of the tree.
QIcon root();
QVariantList choices(const QString& current = {});
}
