-- Selection closes F3. Reopen for the next step. No text from a name is executed.
local choices, pending = {}, nil
local function show(rows)
	if type(ui.page) == "function" then ui.page({title="Admin", rows=rows}) end
end
local function reset()
	choices, pending = {}, nil
	local rows = {{id="list", label="List players to kick", admin=true},
		{id="watch", label="List players to spectate", admin=true}}
	if type(spectating) == "function" and spectating() then
		table.insert(rows, {id="unwatch", label="Stop spectating", admin=true})
	end
	show(rows)
end
on("resource_started", reset)
net.on("moderation:list", function(list)
	reset()
	local rows = {{id="list", label="Refresh players", admin=true}}
	for _, p in list do
		local key = "pick" .. p.ticket
		choices[key] = p
		table.insert(rows, {id=key, label="Kick #" .. p.id .. " " .. p.name .. "?", admin=true})
	end
	show(rows)
	ui.notify("Open Admin again to choose a player.")
end)
net.on("moderation:spectate_list", function(list)
	reset()
	local rows = {{id="cancel", label="Back", admin=true}}
	for _, p in list do
		if type(p) == "table" and type(p.id) == "number" and p.id % 1 == 0 then
			local key = "watch" .. p.id
			choices[key] = {watch=p.id}
			table.insert(rows, {id=key, label="Spectate #" .. p.id .. " " .. tostring(p.name), admin=true})
		end
	end
	show(rows)
	ui.notify("Open Admin again to choose whom to spectate.")
end)
-- The Stop row comes and goes with spectating.
on("server_notice", function() if not pending and next(choices) == nil then reset() end end)
on("menu_select", function(key)
	if key == "list" then
		reset()
		execute("kick list")
	elseif key == "watch" then
		reset()
		execute("spectate list")
	elseif key == "unwatch" then
		reset()
		execute("spectate")
	elseif key == "cancel" then
		reset()
	elseif choices[key] and choices[key].watch then
		local id = choices[key].watch
		reset()
		execute("spectate #" .. id)
	elseif pending and key == "yes" .. pending.ticket then
		local p = pending
		reset()
		execute("kick confirm #" .. p.id .. " " .. p.ticket)
	elseif choices[key] then
		pending, choices = choices[key], {}
		show({{id="cancel", label="Cancel", admin=true},
			{id="yes" .. pending.ticket, label="Confirm kick #" .. pending.id .. " " .. pending.name, admin=true}})
		ui.notify("Open Admin again to confirm or cancel.")
	end
end)
