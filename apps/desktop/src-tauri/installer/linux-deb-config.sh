#!/bin/sh
if [ -r /usr/share/debconf/confmodule ]; then
    . /usr/share/debconf/confmodule
    db_input medium shared/private-ai-proxy/add-repository && db_go
fi
exit 0
