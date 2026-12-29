// macOS menu bar item shown while a remote session is active. Run by `osascript -l JavaScript`.
ObjC.import("Cocoa");
ObjC.import("stdlib");

function run(argv) {
  const app = $.NSApplication.sharedApplication;
  app.setActivationPolicy($.NSApplicationActivationPolicyAccessory);
  ObjC.registerSubclass({
    name: "PulseTarget",
    methods: {
      "disconnect:": {
        types: ["void", ["id"]],
        implementation: function () {
          const line = $("disconnect\n").dataUsingEncoding($.NSUTF8StringEncoding);
          $.NSFileHandle.fileHandleWithStandardOutput.writeData(line);
          $.exit(0);
        },
      },
    },
  });
  const target = $.PulseTarget.alloc.init;
  const item = $.NSStatusBar.systemStatusBar.statusItemWithLength(-1); // variable width
  item.button.title = "🔴 " + argv[0];
  const menu = $.NSMenu.alloc.init;
  const entry = $.NSMenuItem.alloc.initWithTitleActionKeyEquivalent("Disconnect", "disconnect:", "");
  entry.target = target;
  menu.addItem(entry);
  item.menu = menu;
  // Lets a test press the menu item without touching the mouse.
  if (argv[1] === "selftest") {
    delay(1);
    menu.performActionForItemAtIndex(0);
  }
  app.run;
}
