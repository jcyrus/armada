use framework "Foundation"
use scripting additions

-- Shows its last three arguments: title, subtitle and body. An applet is not
-- given them through `argv`, so they are asked for. They are only ever text.
on run
	set theArguments to (current application's NSProcessInfo's processInfo()'s arguments()) as list
	if (count of theArguments) < 4 then return
	set {theTitle, theSubtitle, theBody} to items -3 thru -1 of theArguments
	display notification (theBody as text) with title (theTitle as text) subtitle (theSubtitle as text)
	-- Leaving at once can lose it.
	delay 1
end run
