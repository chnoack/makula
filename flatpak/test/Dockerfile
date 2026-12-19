# A fresh Ubuntu with Flatpak, the GNOME runtime from Flathub and the
# Makula bundle, for scripts/test-flatpak-ubuntu.sh.
ARG UBUNTU=26.04
FROM ubuntu:${UBUNTU}
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        flatpak dbus weston libglib2.0-bin poppler-utils ca-certificates procps \
    && rm -rf /var/lib/apt/lists/*
RUN flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
# The runtime first, in its own layer, so that later runs reuse it.
RUN flatpak install -y --noninteractive flathub org.gnome.Platform//51
COPY files/ /test/
RUN flatpak install -y --noninteractive /test/makula.flatpak
COPY check.sh /check.sh
CMD ["bash", "/check.sh"]
