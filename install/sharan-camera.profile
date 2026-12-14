# Goes to /etc/sailjail/permissions: what the app needs besides the permissions in its .desktop file.

# Favorites, albums and small pictures: Sharan Camera and Sharan Gallery share them.
mkdir ${HOME}/.local/share/gallery
whitelist ${HOME}/.local/share/gallery
mkdir ${HOME}/.cache/gallery
whitelist ${HOME}/.cache/gallery

# Edit opens the photo in the phone's own gallery.
dbus-user.call com.jolla.gallery=com.jolla.gallery.ui.editFile@/com/jolla/gallery/ui

# Photos and videos are saved the way the phone is held.
include /etc/sailjail/permissions/Sensors.permission

# The settings of version 0.1.0.
whitelist ${HOME}/.config/camera.conf
read-only ${HOME}/.config/camera.conf

# Open for a QR code, and the button for the phone's own camera.
dbus-user.call org.sailfishos.fileservice=org.sailfishos.fileservice.openUrl@/
dbus-user.call com.jolla.camera=com.jolla.camera.ui.showViewfinder@/
