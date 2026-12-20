# A fresh Fedora with what the Makula AppImage takes from the system (the C
# and C++ runtimes, graphics, Wayland and X11, fonts, libmount, the MIME
# database) and a headless Wayland display, for appimage/test.sh.
ARG FEDORA=latest
FROM fedora:${FEDORA}
RUN dnf install -y --setopt=install_weak_deps=False \
        mesa-libEGL mesa-libGL mesa-libgbm mesa-dri-drivers \
        libwayland-client libwayland-egl libwayland-cursor libX11 libX11-xcb libxcb \
        fontconfig freetype google-noto-sans-fonts expat zlib-ng-compat libstdc++ \
        libmount shared-mime-info \
        weston dbus-daemon glib2 procps-ng findutils \
    && dnf clean all
COPY files/ /test/
COPY check.sh /check.sh
CMD ["bash", "/check.sh"]
