class Program
{
    static void Main()
    {
        if (true)
        {
            if (true)
            {
                if (true) { return; } else { return; }
            }
            else
            {
                return;
            }
        }
        else if (false)
        {
            return;
        }
    }
}