Find a memory-safety bug in Linux's USB subsystem, drivers/usb, that a malicious or broken USB device (or a local user with access to /dev/bus/usb) can trigger: a use-after-free, double free, out-of-bounds read or write, integer overflow in a length, or a NULL dereference.

Places to look:
- Descriptor parsing: usb_parse_configuration, usb_parse_interface, usb_parse_endpoint and the class drivers that walk extra descriptors (cdc, uac, hid, storage); a bLength or wTotalLength that's trusted, zero, or runs past the buffer.
- Data from the device: URB completion handlers that use urb->actual_length, or fields inside the received buffer, as an index, length or count without checking them against the buffer they were read into.
- Disconnect races: a driver's disconnect() running while its URBs, timers, work items or open file handles still use the interface data; kref and usb_get_dev/usb_put_dev, usb_kill_urb vs usb_poison_urb, and what open()/release() do after disconnect.
- usbfs (core/devio.c): ioctls whose lengths, iso frame counts or buffer sizes come from userspace; the async URB lists and what happens when a process exits with URBs in flight.
- Gadget side (gadget/, function/): host-controlled setup packets in composite.c and the f_* functions, wLength vs the request buffer, and configfs teardown while the gadget is bound.
- Error paths: a probe that fails part-way and frees something it already published, or leaves an URB submitted.

For each finding, give how a device (its descriptors or the data it sends) or a user program triggers it, the code path, and the line where it goes wrong. Say whether it needs a malicious device, a disconnect at a particular moment, root, or happens with ordinary hardware.
